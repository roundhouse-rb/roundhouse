//! Type inference for Roundhouse IR.
//!
//! Two-level organization:
//! - [`body`] — Rails-agnostic body-typer: walks an `Expr` against a
//!   dispatch table + local `Ctx` and populates every node's `ty`.
//!   Runtime-extraction code calls into this directly.
//! - This module — the Rails dialect layer: builds a
//!   `HashMap<ClassId, ClassInfo>` from `App.models` (schemas,
//!   associations, conventions), orchestrates before_action chains,
//!   and runs the effects pass.
//!
//! MVP scope: annotate expression nodes whose types are derivable
//! from the receiver + method name against a table of known Rails /
//! Ruby method signatures. Unknown expressions get `Ty::Var(0)` as a
//! placeholder; the analyzer never fails, it just produces partial
//! information.
//!
//! What's deliberately out of scope for this pass:
//! - Narrowing through nil / class checks (coming next)
//! - Method return type inference (bodies typed; returns tabulated)
//! - Row-polymorphic parameter types
//! - Generic instantiation beyond `Array<Post>` etc.
//!
//! Each of those comes when a fixture forces it.

pub(crate) mod aasm_surface;
pub(crate) mod action_names;
mod alba;
pub mod relation_params;
pub(crate) mod assoc_pluck;
mod enum_raw_input;
pub(crate) use enum_raw_input::{generated_reads, raw_input_columns, roda_generated_reads};
mod body;
pub(crate) use body::ENUMERABLE_METHODS;
pub(crate) use body::some_operands_take_it;
mod class_configuration;
mod class_state;
mod data;
mod database_identity;
mod class_new;
pub(crate) use body::{creates_rows, indexed_pluck, string_answers};
#[cfg(test)]
pub(crate) use body::counted_first_last;
pub(crate) use body::HashEnumerator;
pub(crate) use body::{RUBY_TOP_LEVEL, ConstResolver, ConstResolverTask, definition_index, has_ambiguous_namespace, is_core_runtime_namespace, is_core_value_constant, platform_constant_type};
pub use body::DefinitionIndex;
pub use body::PreparedConstResolver;
pub mod async_color;
mod attr_writes;
pub mod attribution;
pub mod preload;
pub mod block_refine;
pub mod mutates_self;
mod registry;
pub(crate) use registry::view::VIEW_HELPERS;

/// A job's fields and hooks only the ruby family's runtime defines (runtime/spinel/active_job_serialization.rb).
pub const ACTIVE_JOB_RUBY_FIELDS: &[&str] = &[
    "job_id", "queue_name", "priority", "scheduled_at", "enqueued_at", "executions",
    "provider_job_id", "successfully_enqueued?", "serialize", "run_callbacks",
    "enqueue_error", "set", "enqueue", "concurrency_key",
];
mod test_module;
mod render;
mod jbuilder_locals;
mod ivar_set;
pub(crate) use ivar_set::controller_name_of;
mod effects;
pub(crate) mod diagnostics;
pub(crate) use diagnostics::{datetime_local_time_reads, has_errors, refuse_enum_grouped_calculations, reparsed_bound, warn_in_unreached_views};
pub mod open_classes;
pub(crate) mod forwarding;
mod private_calls;
mod filter_targets;
mod unresolved_mixins;
pub(crate) use unresolved_mixins::delegate_target;
pub mod graphql;
mod harvest_return;
mod fixpoint_bound;
mod fixpoint_check;
mod fixpoint_rounds;
mod oscillation;
pub use fixpoint_rounds::{FixpointRounds, LoopEnd, Restamp};
mod dirty_retype;
mod typing_mode;
mod unify_memo;
mod parallel;
mod inferred_types;
pub mod inquiry;
pub mod indifferent;
pub mod pool;
pub mod promise;
pub(crate) mod hash_keys;
pub use inferred_types::inferred_types;
pub use inquiry::inquirer_methods;
pub use diagnostics::{diagnose, diagnose_helper_modules, diagnose_with_coverage, unknown_receiver_sends, UnknownReceiverSend};
pub use forwarding::dedup_keyword_refusals;

pub use body::{stamp_expected_on_empty_return_tail, BodyTyper, ClassInfo, ConstScope, Ctx};
pub(crate) use body::{PARAM_VALUE, is_param_value, is_request_row};
use render::{
    collect_action_render_partials, collect_action_render_views, collect_content_partial_literals,
    collect_dynamic_render_ivars, content_partial_view_name,
    extract_partial_render_sites, is_layout_view_name, is_partial_view_name,
};
pub(crate) use body::{never_falsy, union_of};
pub(crate) use body::is_bigdecimal;
pub(crate) use body::rebound_names;
pub use preload::{missing_preload_report, PreloadCoverage};

use std::collections::{BTreeMap, BTreeSet};
use crate::det::{HashMap, HashSet};
use rubydex::model::identity_maps::IdentityHashMap;
use rubydex::model::ids::DeclarationId;

use crate::adapter::{DatabaseAdapter, SqliteAdapter};
use crate::App;
use crate::dialect::{
    Action, Controller, ControllerBodyItem, Filter, FilterKind, LibraryClassOrigin,
    MethodDef, MethodReceiver, Model, ModelBodyItem, RenderTarget,
};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::{FnTy, ParamKind, Row, Ty};

/// Classification of a controller's `def pagy` wrapper (own or concern-spliced)
/// for Pagy 43's wrapper allowlist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PagyWrapperKind {
    /// `(collection, **vars)` (1 required positional + `**kwrest`, no other
    /// formals): allowed for implicit `pagy(scope, ...)` calls only.
    ImplicitOnly,
    /// `(*args, **vars)`, `(*, **)`, or `(...)`: allowed for both implicit and
    /// explicit paginator calls.
    Forwarding,
    /// Any other wrapper signature: refused for both implicit and explicit calls.
    Unsupported,
}

impl PagyWrapperKind {
    /// Combine two wrapper constraints across an inheritance chain; the more
    /// restrictive constraint wins (`Unsupported` > `ImplicitOnly` > `Forwarding`).
    pub(crate) fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unsupported, _) | (_, Self::Unsupported) => Self::Unsupported,
            (Self::ImplicitOnly, _) | (_, Self::ImplicitOnly) => Self::ImplicitOnly,
            (Self::Forwarding, Self::Forwarding) => Self::Forwarding,
        }
    }
}

fn classify_pagy_wrapper(action: &crate::dialect::Action) -> PagyWrapperKind {
    use crate::dialect::AnonymousFormal;
    if !action.opt_params.is_empty()
        || !action.kw_params.is_empty()
        || action.block_param.is_some()
    {
        return PagyWrapperKind::Unsupported;
    }
    let has_kwrest = action.kwrest_param.is_some()
        || action.anonymous_formal == Some(AnonymousFormal::KeywordRest);
    if action.anonymous_formal == Some(AnonymousFormal::Forwarding) {
        return if action.params.fields.is_empty()
            && action.rest_param.is_none()
            && action.kwrest_param.is_none()
        {
            PagyWrapperKind::Forwarding
        } else {
            PagyWrapperKind::Unsupported
        };
    }
    if action.params.fields.is_empty() && action.rest_param.is_some() && has_kwrest {
        return PagyWrapperKind::Forwarding;
    }
    if action.params.fields.len() == 1 && action.rest_param.is_none() && has_kwrest {
        return PagyWrapperKind::ImplicitOnly;
    }
    PagyWrapperKind::Unsupported
}

pub struct Analyzer {
    classes: HashMap<ClassId, ClassInfo>,
    /// Module lookup owner and escaped `self` values; dispatch keeps its original context.
    module_self_types: HashMap<ClassId, (ClassId, Ty)>,
    upload_array_fields: Option<BTreeMap<ClassId, BTreeMap<(Symbol, Vec<Symbol>, Vec<String>), BTreeSet<Symbol>>>>,
    materialized_associations: crate::det::HashSet<Symbol>,
    /// Inferred parameter types per (class, method). Empty after
    /// `Analyzer::new`; populated by `unify_params_from_call_sites`
    /// during the fixpoint loop in `analyze`. Consulted when seeding
    /// a method body's `Ctx::local_bindings` so subsequent typing
    /// passes resolve `Var { name }` against the discovered type
    /// instead of falling back to `Ty::Var` (the unknown sentinel).
    /// The Symbol key is the method name; the Vec aligns positionally
    /// with `MethodDef.params`.
    inferred_params: HashMap<ParamKey, Vec<Ty>>,
    /// Positional slots some call site of the last round passed an
    /// argument nobody typed. The join drops it, so `inferred_params`
    /// holds only the other callers' types.
    open_param_slots: BTreeSet<(ParamKey, usize)>,
    /// The open slots pinned `untyped` once the restamp loop settled,
    /// under `App::pins_unresolved_params`; grows only, so it ends.
    pinned_param_slots: BTreeSet<(ParamKey, usize)>,
    sidecar_slots: SidecarSlots,
    /// The slots with a default some call site leaves to it (`usize::MAX`:
    /// a call of a method whose shape is not known). A slot no call site leaves takes only what
    /// they pass, not its default too: Warden's `add(label, strategy =
    /// nil)` is never called without the class. Grows only.
    defaulted_param_slots: std::sync::Mutex<BTreeSet<(ParamKey, usize)>>,
    /// Set for the typing pass before the first unification only: no
    /// method has a parameter row yet, so a parameter no default types is
    /// one its call sites have not been read for, not one nobody passes
    /// (`Ctx::unseen_params`).
    seeding_unseen_params: bool,
    /// Set for the production rounds' typing passes: a `p ||= v` over a
    /// parameter whose row slot is still pending is left untyped too. The
    /// passes after that loop retype every production body without it.
    deferring_pending_slots: bool,
    /// The classes that pass left a `p ||= v` untyped in: the first
    /// fixpoint round retypes them whatever else moved.
    unseen_or_assign_classes: std::sync::Mutex<crate::det::HashSet<ClassId>>,
    /// Per method name, what the calls by that name in the app's tests
    /// pass. Those calls are callers too, and the unification reads only
    /// the ones that reach a test helper, so `defaulted` reads them here.
    test_call_arities: HashMap<Symbol, TestCalls>,
    /// (class, method) pairs an author wrote a signature for, as opposed
    /// to a `Fn` the registry stamped from the def itself. Only in the
    /// first is an `untyped` slot a statement rather than an inference
    /// gap.
    declared_signatures: crate::det::HashSet<(ClassId, Symbol)>,
    /// Backend-specific effect classification. The analyzer consults
    /// this when deciding whether a Send on an AR model carries
    /// `DbRead` or `DbWrite`. Defaults to `SqliteAdapter` via
    /// `Analyzer::new`; `Analyzer::with_adapter` lets callers plug
    /// in a different backend (Postgres, IndexedDB, D1, …) once
    /// those adapters land in Phase 2.
    adapter: Box<dyn DatabaseAdapter>,
    /// Method names the concern fold copied onto each includer
    /// (instance-side, class-side), per class. Distinguishes "the
    /// includer's own/catalog entry" (never overwritten by the fold)
    /// from "a copy the fold wrote last iteration" (overwritten so each
    /// fixpoint round's refinement of the module's returns propagates).
    concern_folded: HashMap<ClassId, (BTreeSet<Symbol>, BTreeSet<Symbol>)>,
    /// Method names the host fold copied onto each MODULE from its
    /// includers (see `fold_host_surfaces`). Kept out of what the
    /// concern fold copies back down, and rewritten every round.
    host_folded: HashMap<ClassId, BTreeSet<Symbol>>,
    /// Methods whose body ends in `.inquiry` — the evidence
    /// [`inquiry::is_inquiry_predicate`] needs to answer
    /// `content_type.attachment?` as Bool on a `Str` receiver.
    inquirers: crate::det::HashSet<Symbol>,
    /// The app's translations, for `t` / `I18n.t` (see `crate::i18n`).
    i18n: std::sync::Arc<crate::i18n::Catalog>,
    /// `app/helpers` modules, whose bodies run in a view and take
    /// ActionView's `t`.
    helper_modules: crate::det::HashSet<ClassId>,
    /// Which `app/helpers` module answers each helper name in the view
    /// (`App::helper_method_index`), for a helper body's bare calls.
    helper_index: HashMap<Symbol, ClassId>,
    open_classes: open_classes::OpenClasses,
    /// Per-(controller, method) ivar bindings AS REFINED by Phase B,
    /// carried across fixpoint rounds.
    ///
    /// Phase A harvests every binding by typing the body against an
    /// EMPTY ivar context, so any binding that depends on another ivar
    /// comes out `Var` — `MessagesController#set_message` is
    /// `@message = @room.messages.find(…)`, and `@room` is a
    /// before_action's. Phase B fixes that for the controller it is
    /// looking at, but into a local, and Phase A rebuilds the table
    /// from scratch next round, so the refinement never reached a
    /// SUBCLASS: `Messages::ByBotsController#create` calls `super` and
    /// then reads `@message`, and the whole chain it inherits said
    /// `Var`. Persisting it here lets the whole-program fixpoint carry
    /// the answer the way it carries method returns.
    refined_action_bindings: HashMap<(ClassId, Symbol), HashMap<Symbol, Ty>>,
    /// The classes controllers name from their path and the action being run.
    action_names: action_names::ActionNames,
    /// Resolved once from the source snapshot supplied to `Analyzer::new`.
    const_resolver: std::sync::Arc<body::ConstResolver>,
    /// Explicit source-free API mode never certifies source indexing.
    source_indexed: bool,
    /// Inferred values keyed by Rubydex declaration IDs, not by names.
    typed_constants: IdentityHashMap<DeclarationId, Ty>,
    /// Literal Data constants on library classes, keyed by source span.
    data_factories: HashMap<crate::span::Span, Ty>,
    /// Opt-in source analysis; the emit pipeline never registers these facts.
    class_factories: HashMap<crate::span::Span, Ty>,
    /// [`constant_predicates`] of the app.
    constant_predicates: HashMap<(ClassId, Symbol), bool>,
    /// [`predicate_bodies`] of the app.
    predicate_bodies: HashMap<(ClassId, Symbol), (Vec<Symbol>, Expr)>,
    /// [`relation_params::relation_params`] of the app.
    relation_params: relation_params::RelationParams,
    /// What the app stores under each session key, refreshed each production round (`body::app_session_key_types`).
    session_key_types: HashMap<String, Ty>,
    /// [`App::ractor_lowered`].
    ractor_lowered: bool,
    /// [`App::native_object_extend`]: CRuby/JRuby runtime defines `Object#as_json`.
    native_object_extend: bool,
    /// Whether any source class/module/model defines an explicit `def as_json`
    /// instance method (distinct from ActiveRecord's synthesized `as_json`).
    app_defines_as_json: bool,
    /// Whether any app/test class body or top-level statement dynamically defines
    /// or aliases `is_a?` / `kind_of?` (via `define_method`, `define_singleton_method`,
    /// `alias_method`, or test-only `def`), complementing the lazy `source_*_methods`
    /// scan on `BodyTyper`.
    app_defines_custom_is_a: bool,
    /// Per-controller Pagy 43 `def pagy` wrapper classification (own or concern-spliced).
    pagy_wrappers: HashMap<ClassId, PagyWrapperKind>,
    /// Default page size from `Pagy::OPTIONS[:limit]` (20 when unset), for the
    /// Pagy 43 `items:` warning message.
    pagy_default_limit: i64,
    /// Registered Data factories that use the generated initializer, so
    /// `.new` call-site types do not manufacture a source `initialize`.
    data_factories_without_custom_initialize: HashSet<ClassId>,
    /// Precomputed strict descendants of each ancestor class in `self.classes`,
    /// preserving `self.classes`' iteration order so every `BodyTyper` avoids
    /// rescanning the full class table.
    strict_descendants_index: Option<HashMap<ClassId, std::sync::Arc<[ClassId]>>>,
    /// The controller/mailer→view channel as the last production
    /// typing pass harvested it. See [`ViewSeeds`].
    view_seeds: Option<ViewSeeds>,
    /// Reverse call graph, class-level: which classes call
    /// `(receiver class, method)`. Rebuilt from scratch by every
    /// `unify_params_from_call_sites` — same reason
    /// `inferred_params` is, it is a function of the trees the last
    /// typing pass wrote. Read by `dirty_classes_for_retype` to take
    /// a round's changed returns back to the bodies that read them.
    callers_by_target: HashMap<(ClassId, Symbol), crate::det::HashSet<ClassId>>,
    /// Per-controller concern/action bindings and bodies from the last
    /// round that retyped that controller. Reused when a clean
    /// controller still rebuilds channel metadata but skips concern
    /// `analyze_expr` walks.
    controller_action_meta_cache:
        HashMap<ClassId, (HashMap<Symbol, HashMap<Symbol, Ty>>, HashMap<Symbol, Expr>)>,
    /// How the last [`Self::analyze`]'s fixpoint loops ended.
    fixpoint_rounds: FixpointRounds,
    /// What the opt-in fixpoint canaries saw (`fixpoint_check`).
    fixpoint_checks: fixpoint_check::Checks,
    /// Each return and parameter row's movement across the fixpoint's rounds (`oscillation`).
    settle: oscillation::Settle,
    /// [`app_written_ivars`] of this analysis's app: what it reads is the
    /// trees' shape, which typing does not change, and Phase B asked for
    /// it on every typing pass.
    written_ivars: Option<Option<BTreeSet<Symbol>>>,
    /// Per model and library class, the ivars its instance side and its class side write, and its parent
    /// ([`class_ivar_writes`]).
    class_ivar_writes: Option<ClassIvarWrites>,
    /// The parameters of a method every call of which passes a class object ([`compute_class_object_provenance`]).
    class_object_params: crate::det::HashSet<(ClassId, MethodReceiver, Symbol, usize)>,
    /// Zero-arg readers whose body returns a class object (`true` = non-nil, `false` = nilable).
    class_object_readers: crate::det::HashMap<(ClassId, MethodReceiver, Symbol), ClassObjectReaderKind>,
    /// Each class-owned unification work item's send sites and the
    /// targets it calls, as the last unification collected them. A
    /// site is read off its body's stamped types, so a body no typing
    /// pass has rewritten since gives the same sites again.
    site_cache: Vec<OwnedSites>,
    /// Each module included by exactly one class, to that class: whose instance a module body's `SelfInstance` is.
    sole_includers: crate::det::HashMap<ClassId, ClassId>,
    /// The classes whose bodies a typing pass has rewritten since the
    /// last unification; `None` when a pass rewrote every body.
    retyped_since_unify: Option<crate::det::HashSet<ClassId>>,
    /// The constant registry the last typing pass settled on, before the
    /// generated helper constants were added. The next pass starts from
    /// it: a registry that has not moved is confirmed in one round
    /// instead of rebuilt from nothing in two or more.
    settled_constants: Option<(HashMap<Symbol, Ty>, IdentityHashMap<DeclarationId, Ty>)>,
    /// What each body contributed to the two whole-app surveys a
    /// production pass makes ([`BodySurveys`]), and the classes whose
    /// bodies a pass has rewritten since they were taken (`None`: all).
    surveys: BodySurveys,
    retyped_since_survey: Option<crate::det::HashSet<ClassId>>,
    /// Parameter rows and tables kept across fixpoint rounds (see `unify_memo`).
    unify_memo: unify_memo::UnifyMemo,
}

use dirty_retype::{DirtyHints, InferenceSig, dirty_classes_for_retype};
use typing_mode::{TypingMode, UnifyScope, ViewSeeds};

impl Analyzer {
    /// Build an analyzer with the default database adapter
    /// (`SqliteAdapter`). Matches pre-adapter-refactor behavior —
    /// every target that shipped before Phase 2 targets sqlite, so
    /// the default preserves the status quo.
    pub fn new(app: &App) -> Self {
        Self::with_adapter(app, Box::new(SqliteAdapter))
    }

    /// Source consumers may recover retained Class.new identities. Emission
    /// keeps using `new`, preserving its typed IR, refusal stubs and signatures.
    pub fn for_source(app: &App) -> Self {
        let mut analyzer = Self::new(app);
        analyzer.class_factories = class_new::register(app, &analyzer.const_resolver, &mut analyzer.classes);
        analyzer
    }

    /// Build an analyzer with a specific database adapter. Use this
    /// once non-sqlite adapters exist and you want effect inference
    /// to reflect that backend's capability profile.
    pub fn with_adapter(app: &App, adapter: Box<dyn DatabaseAdapter>) -> Self {
        let mut classes: HashMap<ClassId, ClassInfo> = HashMap::default();

        // Module → its own `include`s, for chasing concern-of-concern
        // chains when registering concern-declared model DSL below.
        let module_ids_readers: HashSet<Symbol> = app
            .library_classes
            .iter()
            .filter(|c| c.is_module)
            .flat_map(|c| c.methods())
            .filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str().ends_with("_ids"))
            .map(|m| m.name.clone())
            .collect();
        let module_include_map: HashMap<&ClassId, Vec<ClassId>> = app
            .library_classes
            .iter()
            .filter(|lc| lc.is_module)
            .map(|lc| (&lc.name, lc.cloned_includes()))
            .collect();

        // Parent links for the AR-descent walk, built once: a model's
        // superclass is usually another model (`Story` → `Application
        // Record` → `ActiveRecord::Base`), so the walk needs every
        // model's parent before any single model is seeded.
        let model_parents: HashMap<&ClassId, Option<&ClassId>> =
            app.models.iter().map(|m| (&m.name, m.parent.as_ref())).collect();
        // One index for every model's `reload`/`lock!` seed below: it answers
        // the same walk `source_instance_method` does, memoized per owner.
        let source_methods = SourceMethodIndex::new(app);
        // The models whose calls `lower::secure_token` respells to the
        // runtime's generator: a call it leaves as written must not type.
        let token_generators = crate::lower::secure_token::rails_generator_classes(app);

        let activerecord_import = if crate::lower::activerecord_import::locked(app) { registry::ar::activerecord_import_methods() } else { Vec::new() };
        let kaminari = crate::lower::kaminari::locked(app);
        let opt_int = || Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() };
        for model in &app.models {
            let self_ty = Ty::Class { id: model.name.clone(), args: vec![].into() };
            let array_of_self =
                Ty::Array { elem: std::sync::Arc::new(self_ty.clone()) };
            let relation_of_self = Ty::Relation { of: model.name.clone() };
            // Is this class actually an ActiveRecord model?
            //
            // Everything under `app/models` arrives here as a `Model`,
            // including plain objects that merely LIVE there — lobsters'
            // `Search` (`include ActiveModel::Validations`, `attr_accessor
            // :results, :page, …`) and campfire's `Opengraph::Location` /
            // `Opengraph::Metadata`. Seeding the AR query surface onto
            // those fabricates methods the class does not have, and the
            // fabrication is not inert: an instance receiver resolves
            // `class_methods` BEFORE `instance_methods` (the parent-chain
            // walk in `body/send.rs`), so `@search.page` reached the
            // class-side `page` builder instead of the `attr_accessor`.
            // That mistyped as `Array[Search]` for as long as chain starts
            // were Array-shaped — wrong, but renderable. Convergence
            // (docs/relation-convergence-plan.md C1) made it
            // `Relation[Search]`, which no emitter can render, so a latent
            // wrong answer became a hard error and the gap became visible.
            //
            // The discriminator is INHERITANCE, not the schema. "Has no
            // table in schema.rb" reads like the same question and is not:
            // plenty of genuine models are analyzed without a schema at
            // all (every fixture in tests/analyze.rs that doesn't bother
            // declaring one), and stripping their query surface breaks
            // real dispatch to fix nothing. Descent from `ActiveRecord::
            // Base` is the property that actually decides whether the
            // class has that API.
            //
            // What survives the gate is the catalog's own effect
            // classification: a non-AR class gets no DB-effecting method,
            // and `EffectClass::Pure` — `new`, `instantiate`,
            // `schema_column_names` — stays, which is what keeps
            // `Opengraph::Location.new(image)` typed.
            let is_ar_model = descends_from_active_record(&model.name, &model_parents);

            let mut cls = ClassInfo::default();
            cls.table = Some(model.table.clone());
            cls.active_record_model = is_ar_model;
            let composite = app.schema.tables.get(&model.table.0)
                .and_then(|table| crate::lower::composite_key::columns(model, table))
                .map(|columns| crate::lower::composite_key::key_ty(&columns));
            // Not only for a default scope: SQL written here at compile time knows one key column.
            cls.default_scoped = crate::lower::default_scope::default_scope(model).is_some() || composite.is_some();
            cls.coded_columns = crate::lower::serialize::coded_serialize_decls(model).into_iter().map(|d| d.column).collect();
            cls.attributes = model.attributes.clone();
            cls.primary_key = model.primary_key.clone().or_else(|| app.schema.tables.get(&model.table.0)
                .and_then(|table| table.columns.iter().find(|column| column.primary_key))
                .map(|column| column.name.clone()));
            // The key's type as the schema declares it (#90): the
            // attribute row already carries it under the key column's
            // name — `id`, or the column `create_table primary_key:`
            // named — and `ids` / `id` follow it rather than assuming
            // an integer. No key in the row (a schema-less test model)
            // keeps Rails' default.
            // `ids` selects `primary_key`, which may be a column the schema
            // did not flag (`id: false` plus `self.primary_key = "identifier"`).
            // The attribute row is that column's type. A missing key stays
            // Rails' integer default. An `id` column registered below still
            // overwrites the instance reader when that column exists.
            let key_ty = cls
                .primary_key
                .as_ref()
                .and_then(|name| model.attributes.fields.get(name).cloned())
                .or_else(|| composite.clone())
                .unwrap_or(Ty::Int);

            // AR class-method signatures sourced from the shared
            // catalog (`crate::catalog::AR_CATALOG`). Each entry
            // with a declared `ReturnKind` gets instantiated
            // against this model's Self type and inserted into
            // `class_methods`. Entries with `return_kind = None`
            // are skipped — they exist in the catalog for effect
            // classification but don't (yet) declare their return
            // types. Centralizing the data source here eliminates
            // drift between the previous inline list and the
            // catalog; adding an AR method to the catalog with a
            // return_kind automatically enables it for type
            // inference downstream.
            use crate::catalog::{AR_CATALOG, ReceiverContext, ReturnKind};
            let instantiate =
                |kind: ReturnKind| -> Ty { instantiate_return_kind(kind, &model.name) };
            for entry in AR_CATALOG {
                if entry.receiver != ReceiverContext::Class {
                    continue;
                }
                // No table, no database surface — see `has_table`.
                if !is_ar_model && entry.effect != crate::catalog::EffectClass::Pure {
                    continue;
                }
                let Some(kind) = entry.return_kind else { continue };
                cls.class_methods.insert(Symbol::from(entry.name), instantiate(kind));
            }
            // AR class-side framework methods not yet in the catalog.
            // `Model.transaction { ... }` runs the block in a DB
            // transaction; we don't model the block-yield through
            // catalog metadata so it sits here. `connection` returns
            // an AR connection adapter (gradual). `establish_connection`
            // / `connection_pool` similarly. Block-yielding ones
            // return whatever the block returned, which we don't
            // statically track — Untyped is the gradual escape.
            cls.class_methods.insert(Symbol::from("transaction"), Ty::Untyped);
            // `Model.uncached { ... }`: the block's reads skip the query
            // cache (runtime/ruby/active_record/connection.rb's
            // `Base.uncached`), and its value is the block's, as
            // `transaction`'s is.
            cls.class_methods.insert(Symbol::from("uncached"), Ty::Untyped);
            // Write-guard scopes on a single database are answered by the
            // Spinel and CRuby runtimes; other targets keep the refusal in
            // `analyze::database_identity` / `analyze::diagnostics`.
            if is_ar_model {
                cls.class_methods.insert(Symbol::from("while_preventing_writes"), Ty::Untyped);
                cls.class_methods.insert(Symbol::from("current_preventing_writes"), Ty::Bool);
            }
            // Inherited from Base in a routed app (below); a view's call on the connection class resolves here.
            for (method, ty) in ROUTED_SCOPE_METHODS.iter().filter(|_| app.database_routes.is_some()) {
                cls.class_methods.insert(Symbol::from(*method), ty.clone());
            }
            if kaminari && is_ar_model {
                for (name, ty) in [("default_per_page", Ty::Int), ("max_per_page", opt_int()), ("max_pages", opt_int())] {
                    cls.class_methods.entry(Symbol::from(name)).or_insert(ty);
                }
            }
            for (method, ty) in &activerecord_import {
                cls.class_methods.insert(method.clone(), ty.clone());
            }
            cls.class_methods.insert(Symbol::from("current_transaction"), registry::ar::transaction_ty());
            cls.class_methods.insert(Symbol::from("connection"), registry::ar::connection_ty());
            cls.class_methods.insert(Symbol::from("lease_connection"), registry::ar::connection_ty());
            // The block's value, as `transaction`'s (connection.rb's `Base.with_connection`).
            cls.class_methods.insert(Symbol::from("with_connection"), Ty::Untyped);
            cls.class_methods.insert(Symbol::from("connection_pool"), Ty::Untyped);
            cls.class_methods.insert(Symbol::from("establish_connection"), Ty::Untyped);
            cls.class_methods.insert(Symbol::from("table_name"), Ty::Str);
            cls.class_methods.insert(
                Symbol::from("primary_key"),
                if composite.is_some() { Ty::Array { elem: std::sync::Arc::new(Ty::Str) } } else { Ty::Str },
            );
            // Runtime `Base.generate_unique_secure_token(length)`; the
            // `length:` keyword is lowered by `lower::secure_token`.
            if token_generators.contains(&model.name) {
                cls.class_methods.insert(Symbol::from("generate_unique_secure_token"), Ty::Str);
            }
            // Arel entry points: `Model.arel_table` is an `Arel::Table`
            // (`table[:col]` → attribute → predicate node); `Model.arel`
            // (and `relation.arel`, handled in send.rs) is the underlying
            // `Arel::SelectManager`. Typed (not `Untyped`) so advanced
            // scopes that drop into Arel stay typed end-to-end.
            cls.class_methods.insert(
                Symbol::from("arel_table"),
                Ty::Class { id: ClassId(Symbol::from("Arel::Table")), args: vec![].into() },
            );
            cls.class_methods.insert(
                Symbol::from("arel"),
                Ty::Class { id: ClassId(Symbol::from("Arel::SelectManager")), args: vec![].into() },
            );
            cls.class_methods.insert(Symbol::from("attribute_names"), Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
            cls.class_methods.insert(Symbol::from("column_names"), Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
            cls.class_methods.insert(Symbol::from("columns_hash"), Ty::Untyped);
            cls.class_methods.insert(Symbol::from("columns"), Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
            for sanitizer in ["sanitize_sql", "sanitize_sql_array", "sanitize_sql_for_conditions", "sanitize_sql_like"] {
                cls.class_methods.insert(Symbol::from(sanitizer), Ty::Str);
            }
            cls.class_methods.insert(Symbol::from("base_class"), Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![].into() });
            let class_ty = Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![].into() };
            for family in ["descendants", "subclasses"] {
                cls.class_methods.insert(Symbol::from(family), Ty::Array { elem: std::sync::Arc::new(class_ty.clone()) });
            }
            for text in ["quoted_table_name", "inheritance_column", "sti_name", "polymorphic_name"] {
                cls.class_methods.insert(Symbol::from(text), Ty::Str);
            }
            if composite.is_some() {
                // What `ingest::collection_writes` names the rows of an owner's `delete` with.
                cls.class_methods.insert(Symbol::from("_key_condition_sql"), Ty::Str);
            }
            for flag in ["abstract_class?", "table_exists?"] {
                cls.class_methods.insert(Symbol::from(flag), Ty::Bool);
            }
            // `ActiveModel::Name`, the `Type::Value`s and the enum table are
            // objects the registry does not model.
            for opaque in ["model_name", "attribute_types", "defined_enums", "reset_column_information"] {
                cls.class_methods.insert(Symbol::from(opaque), Ty::Untyped);
            }
            // The rest of the class-side query surface — everything
            // from here to the `ids` seed below reads or writes the
            // database, so it is gated on `is_ar_model` for the same
            // reason the DB-effecting catalog entries above are. The
            // catalog can't gate these because they aren't in it.
            if is_ar_model {
                // `Model.unscoped`/`Model.none` return a relation
                // (`Relation { of: Model }`) so chains through them stay
                // typed instead of leaking to `untyped`. (The block form
                // `unscoped { }` returns the block value, which we don't
                // track — the relation type is the better default for the
                // common bare/chained use.) `delete_all`/`update_all` return
                // Int (affected row count).
                cls.class_methods.insert(Symbol::from("unscoped"), relation_of_self.clone());
                cls.class_methods.insert(Symbol::from("default_scoped"), relation_of_self.clone());
                // The ruby-family reopen answers it (connection.rb); a strict target has no `Type::Value` and refuses the constant.
                cls.class_methods.insert(
                    Symbol::from("type_for_attribute"),
                    Ty::Class { id: ClassId(Symbol::from("ActiveRecord::Type::Value")), args: vec![].into() },
                );
                // The same reopen's table description: Doorkeeper's `secret_required?` asks a column whether it may be null.
                cls.class_methods.insert(
                    Symbol::from("columns"),
                    Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: ClassId(Symbol::from("ActiveRecord::Column")), args: vec![].into() }) },
                );
                cls.class_methods.insert(Symbol::from("column_names"), Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
                cls.class_methods.insert(Symbol::from("none"), relation_of_self.clone());
                cls.class_methods.insert(Symbol::from("delete_all"), Ty::Int);
                cls.class_methods.insert(Symbol::from("update_all"), Ty::Int);

                // Chainable query-builder methods beyond the catalog set.
                // Each returns the relation (`Relation { of: Self }`, the
                // same representation the catalog's Class-context builders
                // use), so a scope or controller chain types end-to-end
                // rather than leaking to `untyped` at the first
                // uncatalogued link, and Relation-receiver dispatch in
                // `send.rs` resolves the next step.
                // `entry().or_insert` so a catalog entry or named scope still
                // wins. `not`/`missing` are really `WhereChain` methods
                // (`where.not(...)`/`where.missing(...)`); since `where`
                // already yields the relation, the chain lands on the
                // relation and these resolve there — typing `Model.not`
                // directly is harmless (not real code) and beats `untyped`.
                for builder in [
                    "or", "and", "rewhere", "in_order_of", "reorder", "reselect", "regroup",
                    "except", "only", "unscope", "reverse_order", "left_joins",
                    "readonly", "lock", "from", "extending", "strict_loading",
                    "create_with", "annotate", "optimizer_hints",
                    "not", "missing",
                ] {
                    cls.class_methods
                        .entry(Symbol::from(builder))
                        .or_insert_with(|| relation_of_self.clone());
                }

                // Relation-terminal methods Rails delegates from the class to
                // `all` (`Story.find_each`, `Category.pluck(:name)`). Unlike the
                // builders above these don't return a relation, so they sit
                // outside that loop; their return types match the `Array<Self>`
                // (relation) dispatch in send.rs so a class-side call and the
                // equivalent `.all`-chained call agree. `entry().or_insert` so a
                // catalog entry or named scope still wins. `find_each` &
                // friends yield the element to a block and return the relation
                // for chaining; `pluck`/`pick` project column values (column
                // type unknowable from the name alone → `Array<Untyped>`);
                // `ids` projects primary keys.
                for batch in ["find_each", "find_in_batches"] {
                    cls.class_methods
                        .entry(Symbol::from(batch))
                        .or_insert_with(|| array_of_self.clone());
                }
                cls.class_methods
                    .entry(Symbol::from("build"))
                    .or_insert_with(|| Ty::Class { id: model.name.clone(), args: vec![].into() });
                cls.class_methods
                    .entry(Symbol::from("in_batches"))
                    .or_insert_with(|| relation_of_self.clone());
                for proj in ["pluck", "pick"] {
                    cls.class_methods
                        .entry(Symbol::from(proj))
                        .or_insert_with(|| Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
                }
                cls.class_methods
                    .entry(Symbol::from("ids"))
                    .or_insert_with(|| Ty::Array { elem: std::sync::Arc::new(key_ty.clone()) });
            } // end `if is_ar_model` — class-side query surface

            // Rails' `id` reads the primary-key attribute whatever the
            // column is called: a `create_table primary_key: "identifier"`
            // model has no `id` column, and `record.id` is still the
            // key. The row registered below carries the key under its
            // own name; `id` is aliased to it here.
            if is_ar_model {
                cls.instance_methods.entry(Symbol::from("id")).or_insert(key_ty.clone());
            }

            // Instance methods from schema-derived attributes.
            // These are per-model (column names differ across
            // models), so they stay outside the catalog — the
            // catalog is for per-receiver-kind AR methods, not
            // per-model schema projections.
            //
            // Each column `name` also produces Rails-generated
            // accessors: `name?` (presence predicate, Bool) and
            // `name=` (writer, returns the assigned value). Register
            // all three so `@user.is_admin` (column read),
            // `@user.is_admin?` (predicate), and `@user.user_id = x`
            // (writer) all resolve.
            for (name, ty) in &model.attributes.fields {
                let n = name.as_str();
                // Not the stored value: an enum's reader answers its label, or nil for a value no label names.
                let reader_ty = if crate::dialect::enum_reads_label(model, name) {
                    Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }
                } else {
                    ty.clone()
                };
                if crate::dialect::enum_reads_label(model, name)
                    && app.schema.tables.get(&model.table.0).is_some_and(|t| t.columns.iter().any(|c| &c.name == name && c.nil_until_saved))
                {
                    cls.label_columns.insert(name.clone());
                }
                // What `super` in an overriding accessor calls (`column_accessors::rewrite_super`).
                cls.instance_methods.entry(Symbol::from(format!("_read_{n}_raw"))).or_insert(reader_ty.clone());
                cls.instance_methods.insert(name.clone(), reader_ty);
                if model.enums.contains_key(name) {
                    // What was assigned, in any form the writer takes, or the stored value.
                    let raw_ty = Ty::Union { variants: vec![ty.clone(), Ty::Str, Ty::Sym, Ty::Nil].into() };
                    cls.instance_methods.entry(Symbol::from(format!("{n}_before_type_cast"))).or_insert(raw_ty);
                } else if app.native_object_extend {
                    cls.instance_methods.entry(Symbol::from(format!("{n}_before_type_cast"))).or_insert(Ty::Untyped);
                }
                let predicate = Symbol::from(format!("{n}?"));
                cls.instance_methods.entry(predicate).or_insert(Ty::Bool);
                let writer = Symbol::from(format!("{n}="));
                cls.instance_methods.entry(writer).or_insert(ty.clone());
                // ActiveModel::Dirty per-attribute methods Rails generates
                // for every column: `<col>_changed?`,
                // `<col>_previously_changed?`, `saved_change_to_<col>?`
                // (predicates) and `<col>_was` (the prior value).
                for suffix in ["_changed?", "_previously_changed?"] {
                    cls.instance_methods
                        .entry(Symbol::from(format!("{n}{suffix}")))
                        .or_insert(Ty::Bool);
                }
                if app.native_object_extend {
                    cls.instance_methods
                        .entry(Symbol::from(format!("{n}_came_from_user?")))
                        .or_insert(Ty::Bool);
                }
                cls.instance_methods
                    .entry(Symbol::from(format!("saved_change_to_{n}?")))
                    .or_insert(Ty::Bool);
                // `will_save_change_to_<col>?` — the before-save twin of
                // `saved_change_to_<col>?`, the same question as
                // `<col>_changed?`.
                cls.instance_methods
                    .entry(Symbol::from(format!("will_save_change_to_{n}?")))
                    .or_insert(Ty::Bool);
                cls.instance_methods
                    .entry(Symbol::from(format!("{n}_was")))
                    .or_insert(ty.clone());
                // `<col>_change` / `saved_change_to_<col>`: an `[old, new]` pair or nil; `<col>_in_database` /
                // `<col>_before_last_save`: a value of the column's.
                // The snapshot holds what the reader answers (an enum's label), and before a save that changed it there
                // is no value before the last save, whatever the column's NOT NULL says.
                let nilable = |t: &Ty| match t {
                    Ty::Union { variants } if variants.iter().any(|v| matches!(v, Ty::Nil)) => t.clone(),
                    t => Ty::Union { variants: vec![t.clone(), Ty::Nil].into() },
                };
                let read_ty = cls.instance_methods.get(name).cloned().unwrap_or_else(|| ty.clone());
                for (affix, read) in [
                    ("_change", Ty::Untyped),
                    ("_change_to_be_saved", Ty::Untyped),
                    ("_previous_change", Ty::Untyped),
                    ("_in_database", read_ty.clone()),
                    ("_before_last_save", nilable(&read_ty)),
                ] {
                    cls.instance_methods.entry(Symbol::from(format!("{n}{affix}"))).or_insert(read);
                }
                cls.instance_methods.entry(Symbol::from(format!("saved_change_to_{n}"))).or_insert(Ty::Untyped);
                // Not `id_previous_change`: the schema pass writes no Dirty reader for `id`.
                if n != "id" {
                    cls.instance_methods.entry(Symbol::from(format!("{n}_previous_change"))).or_insert(Ty::Untyped);
                }
                // `<col>_previously_was` — the after-commit twin of
                // `<col>_was`, generated by ActiveModel::Dirty since
                // Rails 6.0 and SYNTHESIZED by
                // `model_to_library::schema` (which also gives it a
                // hydration baseline so it answers the prior value
                // rather than nil). It was the one member of the family
                // the registry did not name, so campfire's
                // `@membership.involvement_previously_was.inquiry
                // .invisible?` reported `no known method` against a
                // reader the emitted model has.
                cls.instance_methods
                    .entry(Symbol::from(format!("{n}_previously_was")))
                    .or_insert(ty.clone());
            }
            // `typed_store` (activerecord-typedstore) accessors: declared in a
            // DSL block, backed by a serialized column, so absent from the
            // schema-derived attributes above. Register them as typed methods.
            register_typed_store(&model.body, &mut cls.instance_methods);
            // `has_json` schema keys — same situation, JSON instead of
            // YAML, plus the one type the declaration erases.
            register_has_json(&model.body, &mut cls.instance_methods);
            // `serialize :col, coder: …` — the column reads back as the
            // coder's object, not the storage text.
            register_serialized_columns(&model.body, &mut cls.instance_methods);
            // A project extension's attribute macros (`crate::extensions`):
            // gem column DSLs whose attributes read back as the DSL's own
            // value object.
            register_attribute_macros(&model.body, &app.extensions, &mut cls.instance_methods);
            // CarrierWave's `mount_uploader :image, ImageUploader`: the column
            // reads back as the uploader, not the stored filename.
            register_mount_uploader(&model.body, &mut cls.instance_methods);
            // `attribute :name, :type` virtual attributes (ActiveModel) —
            // backed by something other than a schema column, so absent
            // from `model.attributes` above.
            register_ar_attributes(&model.body, &mut cls.instance_methods);
            // Untyped, not the expression's type: the value is whatever the driver returns.
            for name in crate::lower::model_to_library::select_aliases::reader_names(model) {
                cls.instance_methods.entry(name).or_insert(Ty::Untyped);
            }
            // Plain `attr_accessor :previewing, :vote, …` virtual attributes:
            // real methods at runtime, absent from the schema, untyped. Register
            // reader/writer as gradual (`Untyped`) so dispatch resolves them.
            register_attr_accessors(&model.body, &mut cls.instance_methods);
            // `has_secure_password` generates `password=`/
            // `password_confirmation=` writers + `authenticate`.
            register_has_secure_password(&model.body, &mut cls.instance_methods, &mut cls.class_methods, &self_ty);
            for decl in crate::lower::secure_token::secure_token_decls(&model.body) {
                cls.instance_methods.entry(Symbol::from(format!("regenerate_{}", decl.attr))).or_insert(Ty::Bool);
            }
            // `generates_token_for :purpose` — the token round-trip
            // Rails 7.1 added (the guide's unsubscribe link).
            register_generates_token_for(model, &mut cls.instance_methods, &mut cls.class_methods, &self_ty);
            // `friendly_id` — `Model.friendly` is the model's Relation,
            // for the configurations lower::friendly_id synthesizes.
            if crate::lower::friendly_id::config(model).is_some() {
                cls.class_methods
                    .entry(Symbol::from("friendly"))
                    .or_insert(Ty::Relation { of: model.name.clone() });
            }
            // `has_rich_text :body` generates the reader/predicate/
            // writer and the scoped has_one behind them.
            register_has_rich_text(model, &mut cls.instance_methods);
            // Named plain-text association (`has_markdown`) — same surface.
            register_plain_text_attr(model, &app.schema, &mut cls.instance_methods);

            // Named scopes resolve as relation-returning class methods, so
            // `Story.active` types and chains like `Story.active.recent`
            // compose. A scope whose body tail is a query-builder chain
            // seeds `Ty::Relation { of: Self }` — the true lazy-relation
            // type, which Relation-receiver dispatch chains and
            // class-side delegation resolve. A body this classifier
            // can't recognize (terminal tail, block-taking hop,
            // cross-model root) keeps the legacy `Array[Self]` stand-in,
            // whose `Array[Class]` dispatch delegates the same way.
            // Scope bodies are typed separately; this only records the
            // call surface. `or_insert` so an explicit catalog method
            // still wins.
            let scope_names: crate::det::HashSet<Symbol> =
                model.scopes().map(|s| s.name.clone()).collect();
            // Materializing scopes propagate through sibling chains:
            // `scope :page_before, ->(m) { before(m).last_page }` ends in
            // a sibling that ends in `last(PAGE_SIZE)`, and answers that
            // sibling's Array, not a relation. Classify the terminal
            // scopes first, then let each scope whose tail is a
            // materializing sibling (on a relation chain rooted here)
            // inherit that sibling's seed — to a fixpoint, so a chain of
            // such scopes resolves whatever order the file declares them.
            let mut materializing: HashMap<Symbol, Ty> = HashMap::default();
            for scope in model.scopes() {
                if body_tail_terminal_kind(&scope.body, &model.name, &scope_names).is_some()
                    || maps_rows(&scope.body, &model.name, &scope_names)
                {
                    let seed = scope_return_seed(&scope.body, &model.name, &scope_names);
                    materializing.insert(scope.name.clone(), seed);
                }
            }
            loop {
                let mut changed = false;
                for scope in model.scopes() {
                    if materializing.contains_key(&scope.name) {
                        continue;
                    }
                    if let Some(seed) =
                        scope_tail_materializing_sibling(&scope.body, &model.name, &scope_names, &materializing)
                    {
                        materializing.insert(scope.name.clone(), seed);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            for scope in model.scopes() {
                let seed = match materializing.get(&scope.name) {
                    Some(seed) => seed.clone(),
                    None => scope_return_seed(&scope.body, &model.name, &scope_names),
                };
                cls.class_methods.entry(scope.name.clone()).or_insert(seed);
                cls.source_class_methods.insert(scope.name.clone());
                cls.relation_derived.insert(scope.name.clone());
                if materializing.contains_key(&scope.name) {
                    cls.materializing_scopes.insert(scope.name.clone());
                }
            }
            cls.grouping_scopes = crate::lower::group_count::grouping_scopes(model);
            // What aasm's block defines as the class loads (`aasm_surface`); a method the app writes itself wins.
            for (name, ty) in aasm_surface::instance_methods(model) {
                cls.instance_methods.entry(name).or_insert(ty);
            }
            for name in aasm_surface::scope_names(model, app) {
                cls.class_methods.entry(name.clone()).or_insert_with(|| Ty::Relation { of: model.name.clone() });
                cls.relation_derived.insert(name);
            }
            // `has_rich_text :body` declares two preload scopes beside
            // the association (`with_rich_text_body`,
            // `with_rich_text_body_and_embeds`). They are relation-
            // returning like any other scope; the bodies are synthesized
            // at the ruby emit seam.
            for name in crate::lower::rich_text::preload_scope_names(model) {
                cls.class_methods
                    .entry(name)
                    .or_insert(Ty::Relation { of: model.name.clone() });
            }
            if crate::lower::plain_text_attr::record_table_present(&app.schema) {
                for name in crate::lower::plain_text_attr::preload_scope_names(model) {
                    cls.class_methods
                        .entry(name)
                        .or_insert(Ty::Relation { of: model.name.clone() });
                }
            }
            // `has_one_attached :avatar` declares one the same way
            // (`with_attached_avatar`). Same registration, same reason.
            for name in crate::lower::attached::preload_scope_names(model) {
                cls.class_methods
                    .entry(name)
                    .or_insert(Ty::Relation { of: model.name.clone() });
            }
            // And the READER the same macro declares. `lower::attached`
            // synthesizes `def avatar; ActiveStorage::Attached.new(…);
            // end` at the emit seam — after this walk — so without the
            // registration here the method exists in the emitted tree
            // and not in the analyzer's world, which reports it as
            // missing. Registering a synthesized name in BOTH registries
            // is the rule; this one had only half of it.
            for (_span, attr) in crate::lower::attached::attached_attrs(model) {
                cls.instance_methods.entry(attr).or_insert(Ty::Class {
                    id: ClassId(Symbol::from("ActiveStorage::Attached")),
                    args: vec![].into(),
                });
            }
            // `attachment_changes` — `lower::attached::push_attachment_changes`.
            if !crate::lower::attached::attached_attrs(model).is_empty() {
                cls.instance_methods
                    .entry(Symbol::from("attachment_changes"))
                    .or_insert_with(crate::lower::attached::attachment_changes_ty);
            }
            for (_span, attr) in crate::lower::attached::many_attached_attrs(model) {
                let many_ty = Ty::Class {
                    id: ClassId(Symbol::from("ActiveStorage::AttachedMany")),
                    args: vec![].into(),
                };
                cls.instance_methods.entry(attr.clone()).or_insert(many_ty.clone());
                cls.instance_methods
                    .entry(crate::lower::attached::many_attachments_assoc_name(&attr))
                    .or_insert(many_ty);
                cls.instance_methods
                    .entry(crate::lower::attached::many_attachments_loaded_name(&attr))
                    .or_insert(Ty::Bool);
            }
            // `ActiveStorage::Attachment` helpers synthesized by
            // `lower::attachment_model::push_attachment_record_methods`
            // at the emit seam — register here so `attachment.url` /
            // `.filename` resolve in check the same way the reader
            // macros do.
            if crate::lower::attachment_model::is_attachment_model(model) {
                let blob = Ty::Class {
                    id: ClassId(Symbol::from("ActiveStorage::Blob")),
                    args: vec![].into(),
                };
                let filename = Ty::Class {
                    id: ClassId(Symbol::from("ActiveStorage::Filename")),
                    args: vec![].into(),
                };
                let nilable = |ty: Ty| Ty::Union {
                    variants: vec![ty, Ty::Nil].into(),
                };
                cls.instance_methods
                    .entry(Symbol::from("blob"))
                    .or_insert(nilable(blob));
                cls.instance_methods
                    .entry(Symbol::from("url"))
                    .or_insert(Ty::Str);
                cls.instance_methods
                    .entry(Symbol::from("route_url"))
                    .or_insert(Ty::Str);
                cls.instance_methods
                    .entry(Symbol::from("filename"))
                    .or_insert(nilable(filename));
                cls.instance_methods
                    .entry(Symbol::from("content_type"))
                    .or_insert(nilable(Ty::Str));
            }
            // `attr_accessor :x` — and `attr_accessor *CONST`, which is
            // how campfire's `Opengraph::Metadata` names its four. The
            // reader/writer pair is synthesized by
            // `lower::model_to_library::markers::push_attr_accessor_methods`
            // at the emit seam, AFTER this walk, so the rule the
            // `attached` reader above states applies here too: a name
            // the pipeline writes must be registered where the analyzer
            // can see it, or the method exists in the emitted tree and
            // nowhere else. `self.title = sanitize(strip_tags(title))`
            // in that model's own `sanitize_fields` reported `no known
            // method title= on Class(Opengraph::Metadata)`.
            //
            // `declared_attr_names` is the LOWERING's list, CALLED
            // rather than re-derived: it is the only place that knows
            // the splat form names four fields, and a second copy would
            // go stale the first time either moved.
            //
            // `Untyped` because an `attr_*` declares no type — the same
            // answer the emitted RBS gives it (`attr_reader title:
            // untyped`), and the gradual escape rather than a Var so
            // chains off the reader resolve.
            for name in crate::lower::model_to_library::markers::declared_attr_names(model) {
                let writer = Symbol::from(format!("{}=", name.as_str()));
                cls.instance_methods.entry(name).or_insert(Ty::Untyped);
                cls.instance_methods.entry(writer).or_insert(Ty::Untyped);
            }
            // `attachable_sgid` — the signed GlobalID an
            // `ActionText::Attachable` model mints. Registered for every
            // model rather than only the attachable ones: this walk has
            // no `App`, and the method's TYPE is the same either way;
            // whether it EXISTS is decided at the emit seam, where the
            // include chain is resolvable (`lower::attachable`).
            cls.instance_methods
                .entry(Symbol::from("attachable_sgid"))
                .or_insert(Ty::Str);
            // `to_param` — every concrete model gets a synthesized
            // `id.to_s` (or its own override) at the emit seam
            // (`lower::model_to_library::markers::push_to_param_method`).
            // Register here so analyzer dispatch matches that surface
            // (campfire's `user.to_param` in AvatarsHelper) instead of
            // the Object-extension refusal for an unmodeled call.
            cls.instance_methods
                .entry(Symbol::from("to_param"))
                .or_insert(Ty::Str);
            // Core AR instance methods every model gets. Sourced
            // from the shared catalog — same mechanism as class
            // methods above. Covers mutation (save/update/destroy),
            // state reload, validity predicates, attributes, and
            // errors.
            let inherited = |name: &str| {
                model
                    .parent
                    .as_ref()
                    .is_some_and(|parent| source_methods.instance_method(parent, name))
                    || model_includes_in(model, &source_methods.classes)
                        .iter()
                        .any(|include| source_methods.instance_method(include, name))
            };
            for entry in AR_CATALOG {
                if entry.receiver != ReceiverContext::Instance {
                    continue;
                }
                let Some(kind) = entry.return_kind else { continue };
                // Dispatch checks the model's own table before its includes and
                // parent, so a seed here would hide an override that lives in
                // an included module or a parent class (Ruby's ancestor order
                // puts those ahead of the framework). Seed only when no app
                // source above the model defines the method; the catalog is
                // the fallback for the framework's own definition.
                // Rails' `lock!` calls `reload`, so an override of either hides the seed.
                if inherited(entry.name) || (entry.name == "lock!" && inherited("reload")) {
                    continue;
                }
                // The shared runtime types `reload` and `lock!` as `() -> Base`,
                // but in Rails they answer `self`: keep the receiver's own
                // class so its model methods still resolve on the result.
                let ret = if matches!(entry.name, "reload" | "lock!") {
                    self_ty.clone()
                } else {
                    instantiate(kind)
                };
                cls.instance_methods.insert(Symbol::from(entry.name), ret);
            }
            // AR instance methods not (yet) in the catalog: dirty-tracking
            // snapshots, mass assignment, marked-for-destruction, and the
            // timestamp/column writers. `Bool` for predicates/persistence
            // writers; `Untyped` (gradual) where the return is a
            // heterogeneous changes-hash. Mirrors the class-side Untyped
            // block above. `or_insert` so a catalog entry always wins.
            for (name, ty) in [
                ("marked_for_destruction?", Ty::Bool),
                ("mark_for_destruction", Ty::Bool),
                ("record_timestamps=", Ty::Bool),
                // `runtime/ruby/active_record/base.rb` (schema columns)
                // and its ruby-family reopen in connection.rb (columns a
                // `select` left out read false), as Rails does. Code guarding
                // reads of newer columns relies on it.
                ("has_attribute?", Ty::Bool),
                ("attributes=", Ty::Untyped),
                ("assign_attributes", Ty::Nil),
                ("update_column", Ty::Bool),
                ("update_columns", Ty::Bool),
                ("update_attribute", Ty::Bool),
                ("update_attribute!", instantiate(ReturnKind::BoolOrNil)),
                // The record itself, as `Base` in connection.rb answers a self call.
                ("increment!", Ty::Untyped),
                ("decrement!", Ty::Untyped),
                ("toggle", Ty::Untyped),
                ("toggle!", Ty::Bool),
                // Untyped, not a column type: the column is named only at run time.
                ("read_attribute", Ty::Untyped),
                ("attribute_present?", Ty::Bool),
                ("write_attribute", Ty::Untyped),
                ("attribute_in_database", Ty::Untyped),
                ("attribute_change", Ty::Untyped),
                ("attribute_before_last_save", Ty::Untyped),
                ("saved_changes", Ty::Untyped),
                ("saved_changes?", Ty::Bool),
                // runtime/ruby/active_record/base.rb: String-keyed, as `lower::indifferent_access` reads Rails' indifferent Hash.
                ("changes", crate::analyze::indifferent::of(Ty::Untyped)),
                ("previous_changes", crate::analyze::indifferent::of(Ty::Untyped)),
                ("changed_attributes", crate::analyze::indifferent::of(Ty::Untyped)),
                ("changed", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
                // ActiveModel::Dirty's generic forms (runtime/ruby/active_record/base.rb, its ruby-family reopen in
                // connection.rb): a self call reached them through `Base`, a call on a record did not. Not the private ones
                // (`attribute_will_change!`, `clear_attribute_change`, `restore_attribute!`): Rails refuses those on a record.
                ("changes_to_save", crate::analyze::indifferent::of(Ty::Untyped)),
                ("has_changes_to_save?", Ty::Bool),
                ("changes_applied", Ty::Nil),
                ("attribute_changed?", Ty::Bool),
                ("attribute_was", Ty::Untyped),
                ("attribute_previously_was", Ty::Untyped),
                ("saved_change_to_attribute?", Ty::Bool),
                ("saved_change_to_attribute", Ty::Untyped),
                ("will_save_change_to_attribute?", Ty::Bool),
                ("restore_attributes", Ty::Array { elem: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Str, Ty::Sym].into() }) }),
                ("previously_new_record?", Ty::Bool),
                // Turbo::Broadcastable, which turbo-rails mixes into
                // `ActiveRecord::Base` — so every model answers these,
                // and `lower::model_to_library::broadcasts` rewrites
                // each one to the `Broadcasts.<action>` call the
                // runtime implements. The rewrite reaches a controller
                // body as readily as a model's, which is where campfire
                // writes three of them
                // (`@boost.broadcast_append_to room, :messages, …`), so
                // the analyzer not knowing the name left a hard error
                // on a call the emitted tree gets right. They answer
                // the broadcast, which nothing consumes: `Nil`.
                ("broadcast_append_to", Ty::Nil),
                ("broadcast_prepend_to", Ty::Nil),
                ("broadcast_replace_to", Ty::Nil),
                ("broadcast_update_to", Ty::Nil),
                ("broadcast_remove_to", Ty::Nil),
                // Only the Ruby family's trees answer the rest; `lower::broadcast_calls` reports them for another.
                ("broadcast_before_to", Ty::Nil), ("broadcast_after_to", Ty::Nil),
                ("broadcast_action_to", Ty::Nil), ("broadcast_action_later_to", Ty::Nil),
                ("broadcast_render_to", Ty::Nil), ("broadcast_render_later_to", Ty::Nil),
                ("broadcast_refresh_to", Ty::Nil), ("broadcast_refresh_later_to", Ty::Nil),
                ("broadcast_append_later_to", Ty::Nil), ("broadcast_prepend_later_to", Ty::Nil),
                ("broadcast_replace_later_to", Ty::Nil), ("broadcast_update_later_to", Ty::Nil),
                ("broadcast_append", Ty::Nil), ("broadcast_append_later", Ty::Nil),
                ("broadcast_prepend", Ty::Nil), ("broadcast_prepend_later", Ty::Nil),
                ("broadcast_replace", Ty::Nil), ("broadcast_replace_later", Ty::Nil),
                ("broadcast_update", Ty::Nil), ("broadcast_update_later", Ty::Nil),
                ("broadcast_action", Ty::Nil), ("broadcast_action_later", Ty::Nil),
                ("broadcast_render", Ty::Nil), ("broadcast_render_later", Ty::Nil),
                ("broadcast_refresh", Ty::Nil), ("broadcast_refresh_later", Ty::Nil),
                ("broadcast_remove", Ty::Nil),
            ] {
                // Not over an included module's or parent's own definition, as the catalog's seeds above.
                if inherited(name) {
                    continue;
                }
                cls.instance_methods.entry(Symbol::from(name)).or_insert(ty);
            }
            // The block's value, which nothing here types.
            for (name, ty) in [("suppressing_turbo_broadcasts", Ty::Untyped), ("suppressed_turbo_broadcasts?", Ty::Bool)] {
                cls.class_methods.entry(Symbol::from(name)).or_insert(ty);
            }
            // Not the catalog's `Str`: a key that is not a literal reads whatever its column holds.
            for name in ["read_attribute", "write_attribute"] {
                cls.instance_methods.insert(Symbol::from(name), Ty::Untyped);
            }
            // Associations as instance methods (return types derived from
            // cardinality). Each also gets a writer `name=`: belongs_to/
            // has_one assign a record-or-nil, has_many/HABTM assign a
            // collection. The writer was previously absent, so
            // `comment.story = s` / `tag.category = c` failed dispatch.
            for assoc in model.associations() {
                let (name, ty) = association_member_ty(assoc);
                let writer = Symbol::from(format!("{}=", name.as_str()));
                // An association EXTENSION BLOCK's methods, keyed by
                // the pair, because neither class can hold them: the
                // owner does not answer `grant_to` and neither does
                // the target. `Untyped` is the honest value — the
                // method exists (`lower::model_to_library::
                // associations` flattens it onto the owner as
                // `<assoc>_<name>`), and its RETURN stays gradual
                // until the extension bodies are typed alongside the
                // association proxy work. campfire discards all three
                // (`grant_to`, `revoke_from`, `revise`).
                if let crate::dialect::Association::HasMany { target, extension, through, as_interface, scope, .. } = assoc {
                    if through.is_none()
                        && as_interface.is_none()
                        && scope.as_ref().is_none_or(crate::lower::scope_chain::scope_is_row_preserving)
                    {
                        cls.direct_has_many.insert(name.clone());
                        // Mirrors `lower::scope_chain::build_assoc_registry`'s
                        // `has_many_held`: the association holds what app code
                        // builds, creates or pushes onto it.
                        if model.methods().any(|m| {
                            m.name.as_str() == format!("__hold_{}", name.as_str())
                        }) {
                            cls.held_has_many.insert(name.clone());
                        }
                    }
                    for m in extension {
                        cls.assoc_extensions
                            .entry((name.clone(), m.name.clone()))
                            .or_insert(Ty::Untyped);
                    }
                    // An Array answers no `destroy(record)`, and its `delete` answers the one or nil: the generated method the
                    // call goes to answers the records taken off (`ingest::collection_writes`).
                    use crate::ingest::collection_writes::{DELETE, DESTROY};
                    for (call, prefix) in [("delete", DELETE), ("destroy", DESTROY)] {
                        if model.methods().any(|m| m.name.as_str() == format!("{prefix}{name}")) {
                            let taken = Ty::Array { elem: Ty::Class { id: target.clone(), args: vec![].into() }.into() };
                            cls.assoc_extensions.entry((name.clone(), Symbol::from(call))).or_insert(taken);
                        }
                    }
                    // Flat `<name>_loaded?` — same Bool `model_to_library`
                    // synthesizes for emit. Registered here so `check`
                    // (no post-analyze lower) can type
                    // `message.boosts.loaded?` via `assoc_loaded_ty`
                    // without cataloguing Relation `#loaded?`.
                    cls.instance_methods
                        .entry(Symbol::from(format!("{}_loaded?", name.as_str())))
                        .or_insert(Ty::Bool);
                    cls.instance_methods
                        .entry(Symbol::from(format!("reload_{}", name.as_str())))
                        .or_insert(ty.clone());
                }
                // The singular readers' flat `<name>_loaded?` (Rails'
                // `association(:name).loaded?`), synthesized beside them.
                if matches!(
                    assoc,
                    crate::dialect::Association::HasOne { .. }
                        | crate::dialect::Association::BelongsTo { polymorphic: false, .. }
                ) {
                    cls.instance_methods
                        .entry(Symbol::from(format!("{}_loaded?", name.as_str())))
                        .or_insert(Ty::Bool);
                }
                cls.instance_methods.insert(name, ty.clone());
                cls.instance_methods.entry(writer).or_insert(ty);
                for (name, ty) in association_builder_members(assoc, &app.models, &module_ids_readers) {
                    cls.instance_methods.entry(name).or_insert(ty);
                }
            }

            // Concern-declared model DSL: associations and scopes a
            // mixed-in module's `included do` contributes
            // (Account::Associations' `has_many :statuses`). Registered
            // exactly like the model's own declarations — typed readers
            // + writers for associations, relation-returning class
            // methods for scopes — with the model's own entries winning
            // on a name clash. Includes close transitively (concerns
            // include concerns).
            let includes = model_includes(model);
            {
                let mut queue: Vec<ClassId> = includes.clone();
                let mut seen: BTreeSet<ClassId> = queue.iter().cloned().collect();
                let mut qi = 0;
                while qi < queue.len() {
                    let m = queue[qi].clone();
                    qi += 1;
                    if let Some(nested) = module_include_map.get(&m) {
                        for n in nested.iter() {
                            if seen.insert(n.clone()) {
                                queue.push(n.clone());
                            }
                        }
                    }
                    let Some(items) = app.concern_model_items.get(&m) else { continue };
                    for item in items {
                        match item {
                            ModelBodyItem::Association { assoc, .. } => {
                                let (name, ty) = association_member_ty(assoc);
                                let writer = Symbol::from(format!("{}=", name.as_str()));
                                if matches!(
                                    assoc,
                                    crate::dialect::Association::HasMany { .. }
                                ) {
                                    cls.instance_methods
                                        .entry(Symbol::from(format!(
                                            "{}_loaded?",
                                            name.as_str()
                                        )))
                                        .or_insert(Ty::Bool);
                                }
                                cls.instance_methods.entry(name).or_insert(ty.clone());
                                cls.instance_methods.entry(writer).or_insert(ty);
                                for (name, ty) in association_builder_members(assoc, &app.models, &module_ids_readers) {
                                    cls.instance_methods.entry(name).or_insert(ty);
                                }
                            }
                            ModelBodyItem::Scope { scope, .. } => {
                                cls.class_methods
                                    .entry(scope.name.clone())
                                    .or_insert(array_of_self.clone());
                            }
                            _ => {}
                        }
                    }
                }
            }

            // A reader the app's own code redefines (in the model, or in any
            // module it includes, however deep) is not a plain state read.
            {
                let mut redefined: BTreeSet<Symbol> = BTreeSet::new();
                redefined_reader_names(&model.body, &mut redefined);
                let mut queue: Vec<ClassId> = includes.clone();
                let mut seen: BTreeSet<ClassId> = queue.iter().cloned().collect();
                let mut qi = 0;
                while qi < queue.len() {
                    let m = queue[qi].clone();
                    qi += 1;
                    if let Some(nested) = module_include_map.get(&m) {
                        for n in nested.iter() {
                            if seen.insert(n.clone()) {
                                queue.push(n.clone());
                            }
                        }
                    }
                    if let Some(items) = app.concern_model_items.get(&m) {
                        redefined_reader_names(items, &mut redefined);
                        for n in body_includes(items) {
                            if seen.insert(n.clone()) {
                                queue.push(n);
                            }
                        }
                    }
                    if let Some(names) = app.concern_included_redefs.get(&m) {
                        redefined.extend(names.iter().cloned());
                    }
                    for lc in app.library_classes.iter().filter(|lc| lc.is_module && lc.name == m) {
                        for def in lc.methods() {
                            if def.receiver == crate::dialect::MethodReceiver::Instance {
                                redefined.insert(def.name.clone());
                            }
                        }
                    }
                }
                for name in model.attributes.fields.keys() {
                    if redefined.contains(name) {
                        cls.overridden_attributes.insert(name.clone());
                    }
                }
            }

            // `include Account::FinderConcern` etc. — record the mixins
            // so the concern fold (harvest_returns_to_registry) can copy
            // the module's instance and `class_methods do` surfaces onto
            // this model.
            if !includes.is_empty() {
                cls.includes = includes;
            }

            // Not every parent: only another app model, so an abstract base's enums and methods reach the classes below it.
            if let Some(parent) = model.parent.as_ref().filter(|p| model_parents.contains_key(p)) {
                cls.parent = Some(parent.clone());
            }

            for (attr, default) in &model.class_attr_defaults {
                // `self` in the class body is the class object, which the flattened `Ty::Class` would read as an instance
                let ty = match &*default.node {
                    ExprNode::SelfRef => Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![Ty::Class { id: model.name.clone(), args: vec![].into() }].into() },
                    ExprNode::Lit { value } if !matches!(value, crate::expr::Literal::Nil) => body::lit_ty(value),
                    _ => continue,
                };
                cls.class_vars.insert(attr.clone(), ty);
            }
            classes.insert(model.name.clone(), cls);
        }

        // ActiveRecord::Base literal class, CollectionProxy runtime helper,
        // ActiveRecord::AdapterInterface contract, and the Arel node family —
        // see `registry::ar`.
        registry::ar::register(&mut classes);
        // Single-database write-guard methods on ActiveRecord::Base are carried
        // by the Spinel and CRuby runtimes; non-Spinel/Ruby targets refuse them
        // via `analyze::database_identity` / `analyze::diagnostics`.
        {
            let base = classes.entry(ClassId(Symbol::from("ActiveRecord::Base"))).or_default();
            base.class_methods.entry(Symbol::from("while_preventing_writes")).or_insert(Ty::Untyped);
            base.class_methods.entry(Symbol::from("current_preventing_writes")).or_insert(Ty::Bool);
        }
        // Role and shard switching on the literal Base, which only a routed
        // app's runtime answers; any other app keeps the refusal of an
        // unknown Base method.
        if app.database_routes.is_some() {
            let base = classes.entry(ClassId(Symbol::from("ActiveRecord::Base"))).or_default();
            for (method, ty) in ROUTED_SCOPE_METHODS {
                base.class_methods.entry(Symbol::from(*method)).or_insert(ty.clone());
            }
        }
        registry::ar::register_action_text(&mut classes);
        registry::ar::register_action_cable(&mut classes);
        if crate::ingest::paperclip::used(app) {
            registry::ar::register_paperclip(&mut classes, app.paperclip_stores, app.paperclip_bucket);
        }
        if crate::lower::aws_s3::locked(app) {
            registry::ar::register_aws_s3(&mut classes);
        }
        if crate::ingest::lockbox::used(app) {
            registry::ar::register_lockbox(&mut classes);
        }
        if app.gem_lock.as_ref().is_some_and(|lock| lock.has("redis")) && !app.defines_root("Redis") {
            registry::ar::register_redis(&mut classes);
        }
        if app.gem_lock.as_ref().is_some_and(|lock| lock.has("redis-namespace")) && !app.defines_root("Redis") {
            registry::ar::register_redis_namespace(&mut classes);
        }
        if app.gem_lock.as_ref().is_some_and(|lock| lock.has("connection_pool")) && !app.defines_root(pool::CLASS) {
            registry::ar::register_connection_pool(&mut classes);
        }
        if crate::lower::kaminari::locked(app) {
            registry::ar::register_kaminari(&mut classes);
        }
        if crate::lower::activerecord_import::locked(app) {
            registry::ar::register_activerecord_import(&mut classes);
        }
        if app.gem_lock.as_ref().is_some_and(|lock| lock.has("sentry-ruby")) {
            registry::ar::register_sentry(&mut classes);
        }
        if app.gem_lock.as_ref().is_some_and(|lock| lock.has("audited")) {
            let base = classes.entry(ClassId(Symbol::from("ActiveRecord::Base"))).or_default();
            base.instance_methods.entry(Symbol::from("audit_comment")).or_insert(Ty::Union {
                variants: vec![Ty::Str, Ty::Nil].into(),
            });
            base.instance_methods.entry(Symbol::from("audit_comment=")).or_insert(Ty::Untyped);
        }
        if app.native_object_extend {
            let base = classes.entry(ClassId(Symbol::from("ActiveRecord::Base"))).or_default();
            base.instance_methods
                .entry(Symbol::from("attribute_came_from_user?"))
                .or_insert(Ty::Bool);
            base.instance_methods
                .entry(Symbol::from("read_attribute_before_type_cast"))
                .or_insert(Ty::Untyped);
        }

        // ActiveModel::Validations / Model modules + the ActiveModel::Errors
        // collection and individual ActiveModel::Error classes — see
        // `registry::activemodel`.
        registry::activemodel::register(&mut classes);

        // ActionView view context — the FormBuilder, the mime-responds
        // Collector, the ActionView::Base flat-helper accumulator, and the
        // FlashHash class. See `registry::view`. Route helper names are
        // derived once here (via `registry::routes`) and shared with the
        // controller and library-class registrations below.
        let route_helper_names: Vec<String> = registry::routes::route_helper_names(app);
        registry::view::register(&mut classes, app, &route_helper_names);

        // Rails/Time/Date singletons, Ruby stdlib singletons, and the
        // gem-ecosystem catalog fold — see `registry::stdlib`.
        registry::stdlib::register_beside(&mut classes, &crate::source_gem_shake::classes_from_source(app));

        // ActionController::Base.helpers proxy + the hardcoded
        // ApplicationController surface (params/session/render, flash,
        // respond_to, route helpers, Devise scope helpers) — see
        // `registry::controllers`. Runs after view::register because the
        // Devise fold also augments ActionView::Base.
        registry::controllers::register(&mut classes, app, &route_helper_names);
     // User-authored RBS sidecars. Signatures discovered under
        // `sig/**/*.rbs` at ingest time apply on top of the hardcoded
        // catalog — later entries win, so RBS overrides conventions
        // when both declare the same method. All RBS methods land in
        // `instance_methods` since dispatch consults both tables and
        // parse_app_signatures doesn't yet distinguish singleton vs
        // instance; per-kind separation is a follow-up when it matters.
        let rbs_only_classes: HashSet<ClassId> = app.rbs_signatures.keys()
            .filter(|id| !classes.contains_key(*id))
            .cloned()
            .collect();
        for (class_id, methods) in &app.rbs_signatures {
            let cls = classes.entry(class_id.clone()).or_default();
            for (name, ty) in methods {
                if !cls.instance_methods.contains_key(name) {
                    cls.sidecar_only_instance_methods.insert(name.clone());
                }
                cls.instance_methods.insert(name.clone(), ty.clone());
            }
        }
        // The `[]` the graphql-ruby ingest declares marks an input object.
        for (class_id, name) in &app.graphql_signatures {
            if name.as_str() == "[]" {
                if let Some(cls) = classes.get_mut(class_id) {
                    cls.reads_arguments_by_key = true;
                }
            }
        }

        // Library classes (route-helper/Singleton includes, superclass links),
        // ActionMailer classes, ActiveJob classes, and Sidekiq workers —
        // see `registry::library`.
        let catalog_classes: HashSet<ClassId> = classes.keys().cloned().collect();
        registry::library::register(&mut classes, app, &route_helper_names);
        registry::stdlib::register_config_for(&mut classes, app);
        for (class, readers) in crate::ingest::method_missing_readers() {
            let Some(cls) = classes.get_mut(&ClassId(Symbol::from(*class))) else { continue };
            for (name, held) in readers.iter() {
                let (base, nilable) = held.strip_suffix('?').map_or((*held, false), |b| (b, true));
                let ty = if base == "String" { Ty::Str } else { Ty::Class { id: ClassId(Symbol::from(base)), args: vec![].into() } };
                let ty = if nilable { Ty::Union { variants: vec![ty, Ty::Nil].into() } } else { ty };
                cls.missing_readers.insert(Symbol::from(format!("{name}?")), Ty::Bool);
                cls.missing_readers.insert(Symbol::from(*name), ty);
            }
        }

   
        // A helper object built from a YAML table
        // (`WebUrlHelpers = Factory.create(YAML.load_file(…)["paths"])`):
        // one path/URL String per generated name. See
        // `ingest::generated_helpers`.
        for (constant, names) in &app.generated_helper_methods {
            let cls = classes.entry(constant.clone()).or_default();
            for name in names {
                cls.class_methods.entry(name.clone()).or_insert(Ty::Str);
            }
        }

        // Controllers: register each as a known class so self-method
        // dispatch (a bare `find_story` inside an action) resolves against
        // the controller's own methods and walks the parent chain to the
        // hardcoded ApplicationController surface (params/session/render).
        // Return types are filled by `harvest_returns_to_registry` during
        // the fixpoint; here we only establish the class and its parent
        // link. `or_default` preserves the hardcoded ApplicationController
        // entry when a real `application_controller.rb` is also present —
        // we only set its parent, never clobber its methods.
        for controller in &app.controllers {
            let includes = controller_includes(controller);
            let cls = classes.entry(controller.name.clone()).or_default();
            if controller.parent.is_some() {
                cls.parent = controller.parent.clone();
            }
            // `include IntervalHelper` etc. — mixed-in helper methods
            // (e.g. `time_interval`) are callable via implicit self in
            // every action. Recording the mixin lets dispatch resolve
            // them against the helper's registered instance methods.
            if !includes.is_empty() {
                cls.includes = includes;
            }
            for sibling in &controller.sibling_classes {
                let id = ClassId(sibling.name.clone());
                classes.entry(id).or_default().parent = Some(ClassId(sibling.parent.clone()));
            }
        }

        // Classes a locked gem's RBI declares. After everything the app
        // and the catalog register, so it only ever adds.
        registry::gem_boundary::register(&mut classes, app);

        // Which registered classes the app itself declares: a bare name
        // reaches those through Ruby's constant lookup only (see
        // Rubydex).
        for id in app
            .models
            .iter()
            .map(|m| &m.name)
            .chain(app.controllers.iter().map(|c| &c.name))
            .chain(app.library_classes.iter().map(|lc| &lc.name))
        {
            if let Some(info) = classes.get_mut(id) {
                info.app_declared = true;
            }
        }
        for sibling in app.controllers.iter().flat_map(|c| &c.sibling_classes) {
            if let Some(info) = classes.get_mut(&ClassId(sibling.name.clone())) {
                info.app_declared = true;
            }
        }
        let mut by_name: HashMap<&ClassId, Vec<&crate::dialect::LibraryClass>> = HashMap::default();
        for lc in &app.library_classes {
            by_name.entry(&lc.name).or_default().push(lc);
        }
        fn has_included_initialize(
            defs: &[&crate::dialect::LibraryClass],
            by_name: &HashMap<&ClassId, Vec<&crate::dialect::LibraryClass>>,
            seen: &mut crate::det::HashSet<ClassId>,
        ) -> bool {
            for class in defs {
                for inc in class.includes() {
                    if !seen.insert(inc.clone()) {
                        continue;
                    }
                    if let Some(mod_defs) = by_name.get(inc) {
                        if mod_defs.iter().any(|m| {
                            m.methods().any(|md| {
                                md.name.as_str() == "initialize"
                                    && md.receiver == crate::dialect::MethodReceiver::Instance
                            })
                        }) || has_included_initialize(mod_defs, by_name, seen)
                        {
                            return true;
                        }
                    }
                }
            }
            false
        }
        let structs_kept = app.struct_constants_kept();
        for name in by_name.keys() {
            let mut current: Option<&ClassId> = Some(*name);
            for _ in 0..32 {
                let Some(cur_id) = current else { break };
                let Some(defs) = by_name.get(cur_id) else { break };
                // A class-side `new` in any reopening decides what `new` takes.
                if defs.iter().any(|class| {
                    class.methods().any(|m| m.name.as_str() == "new" && m.receiver == crate::dialect::MethodReceiver::Class)
                }) {
                    break;
                }
                // Not the struct's constructor any more: a subclass, reopening, or
                // included module's own `initialize` decides what `new` takes.
                if defs.iter().any(|class| {
                    class.origin.is_none()
                        && class.methods().any(|m| m.name.as_str() == "initialize" && m.receiver == crate::dialect::MethodReceiver::Instance)
                }) || has_included_initialize(defs, &by_name, &mut crate::det::HashSet::default())
                {
                    break;
                }
                // Ruby's own constructor takes keywords either way.
                if structs_kept.contains(cur_id) {
                    break;
                }
                let struct_origin = defs.iter().find_map(|class| class.origin.as_ref());
                match struct_origin {
                    Some(
                        crate::dialect::LibraryClassOrigin::StructSuperclass { keyword_init: false, .. }
                            // Omitted `keyword_init`, Ruby binds keywords by member name; written
                            // `false`, it passes them as one Hash to the first member. Inference
                            // binds them by name either way, so both stay refused.
                            | crate::dialect::LibraryClassOrigin::StructConstant { keyword_init: false, .. }
                    ) => {
                        if let Some(info) = classes.get_mut(*name) {
                            info.positional_struct = true;
                        }
                        break;
                    }
                    Some(
                        crate::dialect::LibraryClassOrigin::StructSuperclass { keyword_init: true, .. }
                            | crate::dialect::LibraryClassOrigin::StructConstant { keyword_init: true, .. }
                    ) => {
                        // Predicate-member structs synthesize `def initialize(**attrs)`
                        // which already accepts String keys and arbitrary kwargs.
                        let takes_kwrest = defs.iter().any(|class| {
                            class.methods().any(|m| {
                                m.name.as_str() == "initialize"
                                    && m.receiver == crate::dialect::MethodReceiver::Instance
                                    && m.params.iter().any(|p| p.from_kwrest || (p.keyword && p.rest))
                            })
                        });
                        if !takes_kwrest
                            && let Some(info) = classes.get_mut(*name)
                        {
                            info.keyword_struct = true;
                        }
                        break;
                    }
                    _ => {}
                }
                current = defs.iter().find_map(|class| class.parent.as_ref());
            }
        }
        // Not wholly the app's: declaring a constant an unmodeled gem defines reopens it.
        if let Some(census) = app.gem_lock.as_ref().map(crate::gems::GemCensus::of) {
            for (id, info) in classes.iter_mut() {
                if info.app_declared && info.parent.is_none() && crate::gems::gem_defining_constant(&census, id.0.as_str()).is_some() {
                    info.open = true;
                }
            }
        }

        // `version :thumb` in a CarrierWave uploader gives it the reader `image.thumb`, the version's own uploader, which
        // `lower::mount_uploader` writes after this walk. `or_insert`: an uploader's own `def` of the name keeps its type.
        for (uploader, versions) in crate::lower::mount_uploader::declared_versions(app) {
            let info = classes.entry(uploader.clone()).or_default();
            for name in versions {
                info.instance_methods.entry(name).or_insert(Ty::Class { id: uploader.clone(), args: vec![].into() });
            }
        }
        registry::class_side::mark(&mut classes, app, &catalog_classes);
        for id in &app.current_attribute_classes {
            classes.entry(id.clone()).or_default().is_current_attributes = true;
        }

        for (id, method) in app.models.iter()
            .flat_map(|model| model.methods().map(move |method| (&model.name, method)))
            .chain(app.library_classes.iter()
                .flat_map(|class| class.methods().map(move |method| (&class.name, method))))
        {
            if method.params.iter().any(|p| p.from_keyword) {
                let info = classes.entry(id.clone()).or_default();
                match method.receiver {
                    crate::dialect::MethodReceiver::Instance => &mut info.from_keyword_instance_methods,
                    crate::dialect::MethodReceiver::Class => &mut info.from_keyword_class_methods,
                }
                .insert(method.name.clone());
            }
            if method.receiver == crate::dialect::MethodReceiver::Class {
                classes.entry(id.clone()).or_default().source_class_methods.insert(method.name.clone());
                // A source finder delegate owns even an unresolved return.
                // Harvesting must start from unknown, not retain the
                // catalog's record seed when that body cannot be typed.
                if matches!(method.name.as_str(), "find_by" | "find_by!")
                    && method.signature.is_none()
                    && !app.rbs_signatures.get(id).is_some_and(|s| s.contains_key(&method.name))
                    && let Some(info) = classes.get_mut(id).filter(|c| c.active_record_model)
                {
                    info.class_methods.insert(method.name.clone(), Ty::Untyped);
                }
                if expr_calls_super(&method.body) {
                    classes.entry(id.clone()).or_default().delegating_class_methods.insert(method.name.clone());
                }
            } else {
                classes.entry(id.clone()).or_default().source_instance_methods.insert(method.name.clone());
                let by_visibility = if method.visibility == crate::dialect::MethodVisibility::Public {
                    &mut classes.entry(id.clone()).or_default().public_instance_methods
                } else {
                    &mut classes.entry(id.clone()).or_default().nonpublic_instance_methods
                };
                by_visibility.insert(method.name.clone());
                if method.name.as_str() == "each" && forwards_block_to_each(method) {
                    classes.entry(id.clone()).or_default().each_forwards_block = true;
                }
                if expr_calls_super(&method.body) {
                    classes.entry(id.clone()).or_default().delegating_instance_methods.insert(method.name.clone());
                }
            }
            if method.receiver == crate::dialect::MethodReceiver::Instance
                && method.name.as_str() == "initialize"
            {
                classes.entry(id.clone()).or_default().implements_initializer = !expr_calls_super(&method.body);
            }
            if method.receiver == crate::dialect::MethodReceiver::Class
                && method.name.as_str() == "new"
            {
                classes.entry(id.clone()).or_default().declares_constructor = true;
                classes.entry(id.clone()).or_default().constructor_calls_super = expr_calls_super(&method.body);
            }
        }
        use crate::dialect::ControllerBodyItem;
        // Visibility is positional: a bare `private` makes what follows
        // private. Any other visibility call (`protected`, `public`,
        // `private :name`, `private def …`) is not modeled, so every
        // action then counts as both, which `lower::respond_to` leaves
        // unanswered. Per controller NAME: such a call in one reopening
        // (`private :ping`) can name an action another one defines.
        let unmodeled_visibility: crate::det::HashSet<&ClassId> = app
            .controllers
            .iter()
            .filter(|controller| {
                controller.body.iter().any(|item| {
                    matches!(item, ControllerBodyItem::Unknown { expr, .. }
                        if matches!(&*expr.node, crate::expr::ExprNode::Send { recv: None, method, .. }
                            if matches!(method.as_str(), "private" | "protected" | "public" | "module_function")))
                })
            })
            .map(|controller| &controller.name)
            .collect();
        for controller in &app.controllers {
            let unmodeled = unmodeled_visibility.contains(&controller.name);
            let entry = classes.entry(controller.name.clone()).or_default();
            let mut private = false;
            for item in &controller.body {
                match item {
                    ControllerBodyItem::PrivateMarker { .. } => private = true,
                    ControllerBodyItem::Action { action, .. } => {
                        entry.source_instance_methods.insert(action.name.clone());
                        if unmodeled || !private {
                            entry.public_instance_methods.insert(action.name.clone());
                        }
                        if unmodeled || private {
                            entry.nonpublic_instance_methods.insert(action.name.clone());
                        }
                    }
                    _ => {}
                }
            }
        }

        // Mark module declarations before resolving signatures so
        // `body::resolve_declared_type` sees `is_module` for application
        // concern `::ClassMethods` types in RBS/Sorbet method signatures.
        for declaration in &app.library_classes {
            if let Some(info) = classes.get_mut(&declaration.name) {
                info.is_module = declaration.is_module;
            }
        }

        // A class named in a signature means the lexically nearest one
        // (`Capabilities::Charge` inside `ShopifyPayments::Capability`),
        // which is only knowable once every class is registered. Also resolve
        // bare `HashWithIndifferentAccess` in nested scopes to the top-level
        // indifferent type when no enclosing scope defines one of its own.
        let resolved: Vec<(ClassId, Symbol, Ty, Ty)> = app
            .rbs_signatures
            .iter()
            .flat_map(|(class_id, methods)| {
                methods.iter().map(|(name, ty)| {
                    // main's lexical resolution first, then a nested scope's bare HashWithIndifferentAccess.
                    let scoped = resolve_rbs_declared_ty(
                        &body::resolve_declared_type(ty, Some(class_id.0.as_str()), &classes),
                        class_id.0.as_str(),
                        &classes,
                    );
                    (class_id.clone(), name.clone(), ty.clone(), scoped)
                })
            })
            .filter(|(_, _, before, after)| before != after)
            .collect();
        for (class_id, name, before, after) in resolved {
            if let Some(slot) = classes
                .get_mut(&class_id)
                .and_then(|c| c.instance_methods.get_mut(&name))
            {
                if *slot == before {
                    *slot = after;
                }
            }
        }
        // Test helpers are source methods, not a surface invented by test
        // emission. Register their real identities and declarations before
        // source typing; inferred returns converge in the same registry as
        // ordinary application methods.
        test_module::register(&mut classes, app);


        assert!(
            !app.source_index_required || !app.sources.is_empty(),
            "source_index_missing: ingested source app cannot use IR-only analysis"
        );

        let const_resolver = app.const_resolver.for_sources(&app.sources);
        record_class_side_ownership(&mut classes, app, &const_resolver);
        // Keep main's inference/encoding path for source-defined readers.
        // Withdraw only unsupported framework defaults after ownership is known.
        for model in &app.models {
            for name in ["columns_hash", "columns", "attribute_names"] {
                let name = Symbol::from(name);
                if !ClassInfo::class_method_implementation_exists(&classes, &model.name, &name)
                    && !ClassInfo::class_method_ownership_unknown(&classes, &model.name, &name)
                {
                    classes.get_mut(&model.name).unwrap().class_methods.remove(&name);
                }
            }
        }
        let connection = ClassId(Symbol::from("ActiveRecord::Connection"));
        if !source_methods.instance_method(&connection, "indexes") {
            classes.get_mut(&connection).unwrap().instance_methods.remove(&Symbol::from("indexes"));
        }
        let data_factories = data::register(app, &const_resolver, &mut classes, &rbs_only_classes);
        let data_factories_without_custom_initialize = app
            .library_classes
            .iter()
            .filter(|class| {
                matches!(class.origin, Some(LibraryClassOrigin::DataFactory { .. }))
                    && !class.methods().any(|method| method.name.as_str() == "initialize")
            })
            .map(|class| class.name.clone())
            .collect();

        Self {
            materialized_associations: crate::lower::assoc_pluck::materialized_assoc_names(app),
            module_self_types: Self::module_self_types(&classes, app, &const_resolver),
            classes,
            upload_array_fields: None,
            inferred_params: HashMap::default(),
            open_param_slots: BTreeSet::new(),
            pinned_param_slots: BTreeSet::new(),
            sidecar_slots: SidecarSlots::default(),
            defaulted_param_slots: Default::default(),
            seeding_unseen_params: false,
            deferring_pending_slots: false,
            unseen_or_assign_classes: Default::default(),
            test_call_arities: test_call_arities(app),
            declared_signatures: app
                .rbs_signatures
                .iter()
                .flat_map(|(c, ms)| ms.keys().map(move |m| (c.clone(), m.clone())))
                .collect(),
            adapter,
            concern_folded: HashMap::default(),
            host_folded: HashMap::default(),
            refined_action_bindings: HashMap::default(),
            action_names: Default::default(),
            inquirers: inquiry::inquirer_methods(app),
            i18n: std::sync::Arc::clone(&app.i18n),
            helper_modules: app.helper_method_index.values().cloned().collect(),
            helper_index: helper_instance_index(app),
            open_classes: open_classes::OpenClasses::of(app),
            const_resolver,
            source_indexed: !app.sources.is_empty(),
            typed_constants: IdentityHashMap::default(),
            data_factories,
            class_factories: HashMap::default(),
            constant_predicates: constant_predicates(app),
            predicate_bodies: predicate_bodies(app),
            relation_params: relation_params::relation_params(app),
            session_key_types: HashMap::default(),
            ractor_lowered: app.ractor_lowered,
            native_object_extend: app.native_object_extend,
            app_defines_as_json: app.library_classes.iter().any(|lc| {
                lc.methods().any(|m| {
                    m.receiver == MethodReceiver::Instance
                        && m.name.as_str() == "as_json"
                        && !m.name_span.is_synthetic()
                })
            }) || app.models.iter().any(|model| {
                model.methods().any(|m| {
                    m.receiver == MethodReceiver::Instance
                        && m.name.as_str() == "as_json"
                        && !m.name_span.is_synthetic()
                })
            }),
            app_defines_custom_is_a: app_defines_dynamic_is_a(app),
            pagy_wrappers: if app.gem_lock.as_ref().is_some_and(|l| l.has("pagy"))
                && !crate::ingest::pagy_locked_before_43(app)
            {
                app.controllers
                    .iter()
                    .filter_map(|c| {
                        let action = c.actions().find(|a| a.name.as_str() == "pagy")?;
                        Some((c.name.clone(), classify_pagy_wrapper(action)))
                    })
                    .collect()
            } else {
                HashMap::default()
            },
            pagy_default_limit: app.pagy.options_limit.unwrap_or(20),
            data_factories_without_custom_initialize,
            strict_descendants_index: None,
            view_seeds: None,
            callers_by_target: HashMap::default(),
            controller_action_meta_cache: HashMap::default(),
            fixpoint_rounds: FixpointRounds::default(),
            fixpoint_checks: fixpoint_check::Checks::default(),
            settle: oscillation::Settle::default(),
            written_ivars: None,
            class_ivar_writes: None,
            class_object_params: Default::default(),
            class_object_readers: Default::default(),
            site_cache: Vec::new(),
            sole_includers: Default::default(),
            retyped_since_unify: None,
            settled_constants: None,
            surveys: BodySurveys::default(),
            retyped_since_survey: None,
            unify_memo: unify_memo::UnifyMemo::default(),
        }
    }

    /// Build a body-typer borrowing this analyzer's dispatch tables.
    /// Cheap — just a struct with a reference.
    /// Re-join what the app stores under each session key (`body::app_session_key_types`); true when it
    /// moved, so a write typed this round retypes every read of its key, wherever it is.
    fn refresh_session_key_types(&mut self, app: &App) -> bool {
        let keys = body::app_session_key_types(app);
        let moved = keys != self.session_key_types;
        self.session_key_types = keys;
        moved
    }

    fn refresh_strict_descendants_index(&mut self) {
        let mut by_ancestor: HashMap<ClassId, Vec<ClassId>> = HashMap::default();
        for id in self.classes.keys() {
            let mut seen = crate::det::HashSet::default();
            let mut current = self.classes.get(id).and_then(|c| c.parent.as_ref());
            while let Some(p) = current {
                if !seen.insert(p) {
                    break;
                }
                by_ancestor.entry(p.clone()).or_default().push(id.clone());
                current = self.classes.get(p).and_then(|c| c.parent.as_ref());
            }
        }
        self.strict_descendants_index = Some(
            by_ancestor
                .into_iter()
                .map(|(k, v)| (k, std::sync::Arc::from(v)))
                .collect(),
        );
    }

    fn body_typer(&self) -> BodyTyper<'_> {
        let typer = BodyTyper::new(&self.classes)
            .with_module_self_types(&self.module_self_types)
            .with_materialized_associations(&self.materialized_associations)
            .with_inquirers(&self.inquirers)
            .with_i18n(&self.i18n, &self.helper_modules)
            .with_helper_index(&self.helper_index)
            .with_open_classes(&self.open_classes)
            .with_typed_constants(&self.typed_constants)
            .with_data_factories(&self.data_factories);
        let typer = if let Some(index) = self.strict_descendants_index.as_ref() {
            typer.with_strict_descendants(index)
        } else {
            typer
        };
        let typer = typer.with_class_factories(&self.class_factories).with_class_object_readers(&self.class_object_readers).with_constant_predicates(&self.constant_predicates).with_predicate_bodies(&self.predicate_bodies).with_relation_params(&self.relation_params).with_session_key_types(&self.session_key_types).with_names_by_action(!self.action_names.is_empty()).with_ractor_lowered(self.ractor_lowered).with_native_object_extend(self.native_object_extend).with_app_defines_as_json(self.app_defines_as_json).with_app_defines_custom_is_a(self.app_defines_custom_is_a).with_pagy(&self.pagy_wrappers, self.pagy_default_limit);
        if self.source_indexed { typer.with_const_resolver(self.const_resolver.clone()) } else { typer }
    }

    /// The per-class member registry — schema columns, catalog-sourced
    /// AR surface, associations, scopes, and user-defined methods with
    /// their inferred returns (post-fixpoint when read after
    /// [`Self::analyze`]). This is the same table dispatch resolves
    /// against, exposed read-only so IDE consumers ([`crate::ide`]
    /// completion) can *enumerate* what dispatch can *resolve*.
    pub fn class_registry(&self) -> &HashMap<ClassId, ClassInfo> {
        &self.classes
    }

    /// The class registry, with everything else the analysis kept
    /// dropped: the lowerings read only the registry, and the rest (the
    /// call-site, constant and signature caches) grows with the app.
    pub fn into_class_registry(self) -> HashMap<ClassId, ClassInfo> {
        self.classes
    }

    /// Parameter types unified from call sites for `class#method`
    /// (post-fixpoint when read after [`Self::analyze`]), positionally
    /// aligned with the method's declared params. `None` when no call
    /// site contributed. Read-only companion to [`Self::class_registry`]
    /// for consumers assembling full candidate signatures (the gap
    /// footers' pre-filled RBS).
    pub fn inferred_param_types(&self, class: &ClassId, method: &Symbol) -> Option<&[Ty]> {
        self.params_row(class, method).map(|v| v.as_slice())
    }

    // Instance side first: a caller asking by name alone reads the `def` an instance runs, as it did before rows were keyed by side.
    fn params_row(&self, class: &ClassId, method: &Symbol) -> Option<&Vec<Ty>> {
        [MethodReceiver::Instance, MethodReceiver::Class]
            .into_iter()
            .find_map(|side| self.inferred_params.get(&(class.clone(), method.clone(), side)))
    }

    /// How the fixpoint loops of the last [`Self::analyze`] ended; all
    /// [`LoopEnd::NotRun`] before it.
    pub fn fixpoint_rounds(&self) -> FixpointRounds {
        self.fixpoint_rounds
    }

    /// Whether `include <name>` names a source module that only nests
    /// other declarations, at least one of them modeled. Ingest stored
    /// the include as Rubydex resolved it.
    fn includes_source_namespace(&self, name: &str) -> bool {
        self.const_resolver
            .nested_source_namespaces(name)
            .iter()
            .any(|nested| self.classes.contains_key(&ClassId(Symbol::from(nested.as_ref()))))
    }

    /// Walk the app, annotating every expression's `ty` field, then
    /// populating the owning construct's `effects` by visiting the typed tree.
    ///
    /// Two-phase: an initial typing pass over the whole app, then a
    /// whole-program fixpoint loop that (a) harvests inferred return
    /// types from method bodies into the dispatch registry, (b) unifies
    /// parameter types across call sites, and (c) re-runs typing with
    /// the refined registry. Iterates to a fixed point (capped; see
    /// `FIXPOINT_CAP`) using a structural registry snapshot to detect convergence.
    pub fn analyze(&mut self, app: &mut App) {
        let catalog = std::sync::Arc::clone(&self.i18n);
        crate::lower::i18n_translate::with_catalog_plans(&catalog, || self.analyze_cached(app))
    }

    fn analyze_cached(&mut self, app: &mut App) {
        app.unknown_association_targets = unknown_association_targets(app, &self.classes);
        self.upload_array_fields = Some(crate::lower::controller_to_library::params::upload_array_fields(&app.controllers));
        self.fixpoint_checks = fixpoint_check::Checks::start();
        self.settle = oscillation::Settle::default();
        self.written_ivars = None;
        self.class_ivar_writes = class_ivar_writes(app);
        let (readers, params) = compute_class_object_provenance(app, &self.classes);
        self.class_object_readers = readers;
        self.class_object_params = params;
        self.site_cache = Vec::new();
        self.sole_includers = app.sole_includer_of_modules();
        self.retyped_since_unify = None;
        self.settled_constants = None;
        self.surveys = BodySurveys::default();
        self.retyped_since_survey = None;
        self.unify_memo.reset();
        // Before any signature is copied. Anonymous `**` / `...` cannot
        // survive flattened keywords, and `check` does not lower.
        forwarding::restore_anonymous_forward_contracts(app, &self.const_resolver);
        action_names::const_gets_as_constantize(app, &self.classes, &self.const_resolver);
        self.action_names = action_names::ActionNames::of(app, &self.classes);
        app.named_constants = std::mem::take(&mut self.action_names.names);
        // An unresolvable include is a load-time error, not an open method
        // surface. Keep it in the class-body ledger even when no method is called.
        for class in &mut app.library_classes {
            let listed = class.cloned_includes();
            for (i, included) in listed.iter().enumerate() {
                let known = self.classes.contains_key(included)
                    || body::RUBY_TOP_LEVEL.contains(&included.0.as_str())
                    || (class.is_module && in_every_record(included.0.as_str()))
                    // The generated route-helper module ingest records `include Rails.application.routes.url_helpers` as
                    || included.0.as_str() == "RouteHelpers"
                    // A source module that only nests modeled classes (an
                    // implicit namespace: a directory of classes with no
                    // file of its own), included so the class reads its
                    // constants bare; emitted, its nested classes open it.
                    || (self.source_indexed && self.includes_source_namespace(included.0.as_str()));
                if known { continue; }
                if let Some(info) = self.classes.get_mut(&class.name) { info.unresolved_include = true; }
                let detail = format!("{} includes unresolved {}", class.name.0, included.0);
                if class.ran.calls().any(|call| matches!(&call.diagnostic(),
                    Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, detail: old, .. })
                    if construct.as_str() == "include" && old == &detail)) { continue; }
                // The call's own span, carried alongside `includes` since
                // #58 — `Span::synthetic()` when ingest didn't record one
                // (an older cache, or a lowering-synthesized class).
                let span = class.include_spans().nth(i).copied().unwrap_or_default();
                let mut refusal = crate::expr::Expr::new(span,
                    crate::expr::ExprNode::Lit { value: crate::expr::Literal::Nil });
                refusal.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
                    target: None, construct: Symbol::from("include"), detail,
                }));
                class.ran.add_call(refusal);
            }
        }
        for model in &mut app.models {
            for item in &mut model.body {
                let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
                if method.as_str() != "include" { continue; }
                if matches!(&expr.diagnostic(), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "include") {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                }
                let missing: Vec<_> = args.iter().filter_map(|arg| {
                    let ExprNode::Const { path } = &*arg.node else { return None };
                    let id = mixin_path_id(path);
                    let name = id.0.as_str().to_string();
                    let segs: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                    // The model path provides the Attributes API itself
                    // (`markers::push_attribute_api_methods`); a declaration
                    // it can't lower reports on its own line.
                    let known = crate::ingest::util::is_view_helper_marker_include(&segs)
                        || segs == ["ActiveModel", "Attributes"]
                        || crate::ingest::util::is_serialization_marker_include(&segs)
                        // Its one method is the class's when extended; included, it defines a method no form object calls.
                        || segs == ["ActiveModel", "Callbacks"]
                        || in_every_record(&segs.join("::"))
                        || self.classes.contains_key(&id)
                        || body::RUBY_TOP_LEVEL.contains(&name.as_str());
                    (!known).then_some(name)
                }).collect();
                if !missing.is_empty() {
                    if let Some(info) = self.classes.get_mut(&model.name) { info.unresolved_include = true; }
                    expr.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None, construct: Symbol::from("include"),
                        detail: format!("{} includes unresolved {}", model.name.0, missing.join(", ")),
                    }));
                }
            }
        }
        const FIXPOINT_CAP: usize = 12;
        // View-name and dynamic-render ivar sets are invariant across
        // fixpoint rounds — they read source views, not the registry.
        let mut dynamic_render_ivars: crate::det::HashSet<Symbol> =
            crate::det::HashSet::default();
        for view in &app.views {
            collect_dynamic_render_ivars(&view.body, &mut dynamic_render_ivars);
        }
        let existing_view_names: crate::det::HashSet<Symbol> =
            app.views.iter().map(|v| v.name.clone()).collect();
        // Module includes and controller parent links are invariant
        // across fixpoint rounds. Method bodies are too, but typing
        // rewrites the live library-class methods, so this pass keeps
        // a clone for the whole fixpoint (Campfire: 1 initial + 8
        // rounds) instead of borrowing them. The controller loop reads
        // only modules named by `include`/`prepend`, closed over
        // `module_includes`, so modules nothing includes are not copied.
        let module_includes: HashMap<ClassId, Vec<ClassId>> = app
            .library_classes
            .iter()
            .filter(|lc| lc.is_module)
            .map(|lc| (lc.name.clone(), lc.cloned_includes()))
            .collect();
        let module_methods = controller_concern_method_snapshot(app, &module_includes);
        let parent_link_by_name: HashMap<ClassId, Option<ClassId>> = app
            .controllers
            .iter()
            .map(|c| (c.name.clone(), c.parent.clone()))
            .collect();

        // No parameter row exists yet: a `p ||= v` over a parameter the
        // call sites will type is left untyped rather than bound to `v`
        // (`Ctx::unseen_params`).
        self.seeding_unseen_params = true;
        self.unseen_or_assign_classes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        crate::timings::phase("typing passes (initial)", || {
            self.run_typing_passes(
                app,
                &dynamic_render_ivars,
                &existing_view_names,
                &module_methods,
                &module_includes,
                &parent_link_by_name,
                TypingMode::Production { dirty: None },
            )
        });
        self.seeding_unseen_params = false;
        self.deferring_pending_slots = true;
        // Those bodies were typed against no rows, so the first round
        // retypes them even where no row or return moved.
        let mut unseen = std::mem::take(&mut *self.unseen_or_assign_classes.lock().unwrap_or_else(|e| e.into_inner()));

        let mut rounds = FixpointRounds {
            production: LoopEnd::RanToCap,
            views_and_tests: LoopEnd::RanToCap,
            absorb: LoopEnd::NotRun,
            restamp: Restamp { end: LoopEnd::RanToCap, rounds: 0, passes: 0 },
        };
        // Whole-program fixpoint: harvest returns + unify params, re-type,
        // repeat until the registry signature stabilizes. Each round
        // carries a fact one link further, so the cap bounds the longest
        // CHAIN an app can have typed — not a cost most apps pay, since
        // the signature check ends the loop as soon as nothing moves.
        // It was 4, after Spinel's "1-2 iterations typically; 4 is a
        // safety net" (`~/git/spinel/spinel_codegen.rb:7459-7492`), and
        // lobsters never converged under it: `render json: @stories`
        // sits at the end of `.new` args → `initialize` → `@scope` →
        // `with_pagination_info` → `get` → `paginate` → the
        // `get_from_cache` block → its return → the destructuring, which
        // settles on round 9.
        let mut prev_hints = self.capture_dirty_hints();
        for round in 0..FIXPOINT_CAP {
            crate::timings::phase(format_args!("round {round}: harvest returns"), || {
                self.harvest_returns_to_registry(app, false)
            });
            crate::timings::phase(format_args!("round {round}: unify params"), || {
                self.unify_params_from_call_sites(app, UnifyScope::Production)
            });
            self.settle_oscillations(&prev_hints.sig);
            let session_moved = self.refresh_session_key_types(app);
            // Returns+params settle independently of block-value
            // verdicts (`DirtyHints`); both must be quiet before the
            // loop stops, or a newly block-valued method leaves its
            // callers on the registered return instead of the block.
            if unseen.is_empty()
                && !session_moved
                && self.inference_matches(&prev_hints.sig)
                && self.block_value_matches(&prev_hints)
            {
                rounds.production = LoopEnd::Settled(round);
                break;
            }
            // Re-type with the refined registry. Idempotent BodyTyper
            // means a second pass simply resolves dispatches and Var
            // bindings the first pass couldn't — which is also why a
            // class the harvest did not move is a class whose bodies
            // this round would retype to exactly what they already say.
            // Campfire's rounds shrink 191 → 89 → 44 → 29 → 13 → 2
            // classes, ending on the Opengraph/Current/Nokogiri chain,
            // so the later rounds retype the whole app for a handful of
            // returns. `dirty_classes_for_retype` is that handful plus
            // everything that reads it.
            let mut dirty = if session_moved { None } else { self.dirty_classes_for_retype(app, &prev_hints) };
            if let Some(dirty) = dirty.as_mut() {
                dirty.extend(unseen.drain());
            }
            unseen.clear();
            crate::timings::note(match &dirty {
                Some(dirty) => format!("round {round}: retype frontier {} classes", dirty.len()),
                None => format!("round {round}: retype frontier everything"),
            });
            prev_hints = self.capture_dirty_hints();
            crate::timings::phase(format_args!("round {round}: typing passes"), || {
                self.run_typing_passes(
                    app,
                    &dynamic_render_ivars,
                    &existing_view_names,
                    &module_methods,
                    &module_includes,
                    &parent_link_by_name,
                    TypingMode::Production { dirty: dirty.as_ref() },
                )
            });
        }
        self.deferring_pending_slots = false;
        let round_inputs = fixpoint_check::RoundInputs {
            dynamic_render_ivars: &dynamic_render_ivars,
            existing_view_names: &existing_view_names,
            module_methods: &module_methods,
            module_includes: &module_includes,
            parent_link_by_name: &parent_link_by_name,
        };
        if fixpoint_check::verify_on() {
            self.verify_round(app, &round_inputs, fixpoint_check::Loop::Production, None);
            prev_hints = self.capture_dirty_hints();
        }

        // Intermediate rounds skip views/tests: production does not
        // read test helper returns, and unifying from still-untyped view
        // trees for seven rounds was wasted work. After production
        // converges, type views once and then harvest/unify/retype
        // *tests* until helper chains settle. Later test rounds reuse
        // the production+view param snapshot instead of re-walking
        // those trees. If view/test sites moved a production param,
        // retype production until harvested returns stabilize. Nested
        // constructors live in serializer bodies (AuthorResource.new
        // inside ArticleResource.to_h), so each absorb pass must
        // unify WithViews again — Production unify would drop the
        // view sites, and skipping unify leaves nested initialize
        // params as Var. After helper returns absorb those params,
        // views are typed once more so template calls see the
        // harvested helper surface rather than leftover untyped.
        let production_sig = prev_hints.sig.clone();
        let mut production_view_params = None;
        for round in 0..FIXPOINT_CAP {
            crate::timings::phase(
                if round == 0 {
                    "typing passes (views after fixpoint)".to_string()
                } else {
                    format!("round {round}: tests")
                },
                || {
                    if round == 0 {
                        // Views only. The loop above broke because its
                        // harvest+unify moved nothing, so the production
                        // bodies are exactly what the last round typed —
                        // retyping them here was a pass spent confirming
                        // a fixpoint the loop had already proved.
                        self.run_typing_passes(
                            app,
                            &dynamic_render_ivars,
                            &existing_view_names,
                            &module_methods,
                            &module_includes,
                            &parent_link_by_name,
                            TypingMode::ViewsAndTests,
                        );
                    } else {
                        self.type_tests_only(app);
                    }
                },
            );
            self.harvest_returns_to_registry(app, true);
            crate::timings::phase(
                if round == 0 {
                    "unify params (after views)".to_string()
                } else {
                    format!("round {round}: unify params (tests)")
                },
                || {
                    if round == 0 {
                        self.unify_params_from_call_sites(app, UnifyScope::WithViews);
                        production_view_params = Some(self.inferred_params.clone());
                        self.overlay_test_params(app);
                    } else if let Some(snapshot) = production_view_params.as_ref() {
                        self.unify_test_params_onto(app, snapshot);
                    }
                },
            );
            self.settle_oscillations(&prev_hints.sig);
            if self.inference_matches(&prev_hints.sig)
                && self.block_value_matches(&prev_hints)
            {
                rounds.views_and_tests = LoopEnd::Settled(round);
                break;
            }
            prev_hints = self.capture_dirty_hints();
        }
        if fixpoint_check::verify_on() {
            self.verify_round(
                app,
                &round_inputs,
                fixpoint_check::Loop::ViewsAndTests,
                production_view_params.as_mut(),
            );
        }
        if !self.inference_matches(&production_sig) {
            rounds.absorb = LoopEnd::RanToCap;
            let mut absorb_hints = self.capture_dirty_hints();
            // The view/test rounds above moved signatures that
            // production bodies read, and the last production pass
            // predates every one of them — so the first absorb pass is
            // a full retype. Only the rounds after it can be narrowed
            // to what their predecessor moved.
            let mut absorb_dirty: Option<crate::det::HashSet<ClassId>> = None;
            for round in 0..FIXPOINT_CAP {
                crate::timings::phase(
                    if round == 0 {
                        "typing passes (after view unify)".to_string()
                    } else {
                        format!("round {round}: absorb production")
                    },
                    || {
                        self.run_typing_passes(
                            app,
                            &dynamic_render_ivars,
                            &existing_view_names,
                            &module_methods,
                            &module_includes,
                            &parent_link_by_name,
                            TypingMode::Production { dirty: absorb_dirty.as_ref() },
                        )
                    },
                );
                self.harvest_returns_to_registry(app, true);
                self.unify_params_from_call_sites(app, UnifyScope::WithViews);
                if let Some(snapshot) = production_view_params.as_mut() {
                    snapshot.clone_from(&self.inferred_params);
                }
                self.overlay_test_params(app);
                self.settle_oscillations(&absorb_hints.sig);
                let session_moved = self.refresh_session_key_types(app);
                if !session_moved
                    && self.inference_matches(&absorb_hints.sig)
                    && self.block_value_matches(&absorb_hints)
                {
                    rounds.absorb = LoopEnd::Settled(round);
                    break;
                }
                absorb_dirty = if session_moved { None } else { self.dirty_classes_for_retype(app, &absorb_hints) };
                absorb_hints = self.capture_dirty_hints();
            }
        } else {
            // View unify did not move production signatures, but helper
            // *bodies* still need a pass against view-inferred params
            // (`highlight_searched_content`'s `content` is only called
            // from templates) before views are restamped.
            crate::timings::phase("typing passes (helpers after view unify)", || {
                self.run_typing_passes(
                    app,
                    &dynamic_render_ivars,
                    &existing_view_names,
                    &module_methods,
                    &module_includes,
                    &parent_link_by_name,
                    TypingMode::Production { dirty: None },
                )
            });
            let before_harvest = self.capture_inference_sig();
            self.harvest_returns_to_registry(app, true);
            // Not left as harvested: the raw return of a pinned entry would replace its join, and the restamp can exit without another harvest to restore it.
            self.settle.returns(&mut self.classes, &before_harvest.instance, &before_harvest.class_methods);
            // …and that harvest can still move a helper's return, which
            // production bodies read. The absorb branch above ends on a
            // signature check, so it leaves production converged; this
            // branch does not, so it pays the production pass the views
            // stamp below no longer carries.
            crate::timings::phase("typing passes (production after helper harvest)", || {
                self.run_typing_passes(
                    app,
                    &dynamic_render_ivars,
                    &existing_view_names,
                    &module_methods,
                    &module_includes,
                    &parent_link_by_name,
                    TypingMode::Production { dirty: None },
                )
            });
        }
        if fixpoint_check::verify_on() {
            self.verify_round(
                app,
                &round_inputs,
                fixpoint_check::Loop::Absorb,
                production_view_params.as_mut(),
            );
        }
        // Wave 12 types views once against production-only helper
        // returns, then unifies helper params from those sites. Helper
        // returns therefore settle only after the absorb/harvest above.
        // Stamp view trees again so template Sends are not leftover
        // `gradual_untyped` against the pre-unify helper registry
        // (Writebook `leafables/show` `highlight_searched_content`).
        crate::timings::phase("typing passes (views after helper harvest)", || {
            self.run_typing_passes(
                app,
                &dynamic_render_ivars,
                &existing_view_names,
                &module_methods,
                &module_includes,
                &parent_link_by_name,
                TypingMode::ViewsAndTests,
            )
        });
        // Not done at the restamp: lobsters' `upvoter_score` kept the `String` its view site saw before `comment_score_for_user` widened to `Integer | String`.
        // Both loops share one budget of FIXPOINT_CAP production passes: on an app whose production loop ran to its cap, the params or returns here may never settle, and a cap per loop spent up to 12 × 12 full passes.
        // Not settled after a capped absorb: its last harvest may have moved a return that no production body has been typed against.
        let mut returns_settled = rounds.absorb != LoopEnd::RanToCap;
        // What the last restamp pass was given. Its first pass retypes
        // everything; each later one only the frontier of what moved since
        // the pass before, the re-join's params included.
        let mut fed: Option<DirtyHints> = None;
        // One round past the cap: every round that goes on spends a pass, so round FIXPOINT_CAP only re-joins what the last restamp typed, then stops.
        for round in 0..=FIXPOINT_CAP {
            rounds.restamp.rounds = round + 1;
            let before = self.inferred_params.clone();
            self.unify_params_from_call_sites(app, UnifyScope::WithViews);
            self.overlay_test_params(app);
            self.apply_pinned_params();
            self.settle.params(&mut self.inferred_params, &before);
            let session_moved = self.refresh_session_key_types(app);
            if session_moved {
                // Its readers anywhere; the frontier below reads only what the param rows moved.
                fed = None;
            }
            // Not pinned while the loop still moves: a `Var` mid-loop may be an argument the next round types.
            if !session_moved && self.inferred_params == before && returns_settled && !(app.pins_unresolved_params && self.pin_open_params()) {
                rounds.restamp.end = LoopEnd::Settled(round);
                break;
            }
            // Not left to the settled round: a return that nests itself (aasm's callbacks answer arrays of what they
            // answer) moves every pass, and the slot kept the type of the callers that have one.
            if app.pins_unresolved_params && rounds.restamp.passes + 1 >= FIXPOINT_CAP && self.inferred_params == before {
                self.pin_open_params();
            }
            if rounds.restamp.passes == FIXPOINT_CAP {
                break;
            }
            crate::timings::phase("typing passes (after view param restamp)", || {
                // Not retyped until the returns settle before the next re-join: every round then ended on a pass that only confirmed its returns, so a chain of view-fed helpers took two passes per helper instead of one.
                rounds.restamp.passes += 1;
                let dirty = fed.as_ref().and_then(|prev| self.dirty_classes_for_retype(app, prev));
                crate::timings::note(match &dirty {
                    Some(dirty) => format!("restamp pass {}: retype frontier {} classes", rounds.restamp.passes, dirty.len()),
                    None => format!("restamp pass {}: retype frontier everything", rounds.restamp.passes),
                });
                let hints = self.capture_dirty_hints();
                self.run_typing_passes(
                    app,
                    &dynamic_render_ivars,
                    &existing_view_names,
                    &module_methods,
                    &module_includes,
                    &parent_link_by_name,
                    TypingMode::Production { dirty: dirty.as_ref() },
                );
                self.harvest_returns_to_registry(app, true);
                self.settle.returns(&mut self.classes, &hints.sig.instance, &hints.sig.class_methods);
                returns_settled = self.inference_matches(&hints.sig);
                fed = Some(hints);
                self.run_typing_passes(
                    app,
                    &dynamic_render_ivars,
                    &existing_view_names,
                    &module_methods,
                    &module_includes,
                    &parent_link_by_name,
                    TypingMode::ViewsAndTests,
                )
            });
        }
        self.fixpoint_rounds = rounds;
        // Effects are a function of the converged typed trees, not of
        // the fixpoint. Collecting inside every typing round walked
        // the same bodies two or three times per round for no harvest
        // or unify input.
        self.stamp_body_effects(app);

        // Publish the converged param table onto the App for lowerings
        // that build signatures after analysis (the controller lowering
        // reads it for private-helper params). Published AFTER the
        // fixpoint on purpose: mid-loop copies would carry a round's
        // under-informed answers.
        app.relation_params = self.relation_params.clone();
        app.inferred_method_params = self
            .inferred_params
            .keys()
            .filter_map(|(c, m, _)| Some(((c.clone(), m.clone()), self.params_row(c, m)?.clone())))
            .collect();

        // Render sites inside `app/helpers` modules seed partial locals
        // too — lobsters' ApplicationHelper#link_post renders
        // `helpers/_link_post` with `link:` a URL String, and nothing
        // else renders that partial. Harvested only now, off converged
        // bodies, and only where no view site already said something.
        let helper_modules: crate::det::HashSet<ClassId> =
            app.helper_method_index.values().cloned().collect();
        let mut helper_sites: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();
        for lc in app.library_classes.iter().filter(|lc| helper_modules.contains(&lc.name)) {
            for m in lc.methods() {
                let mut targets = Vec::new();
                render::extract_partial_render_sites(
                    &m.body,
                    &Symbol::from("application/_helper"),
                    &mut helper_sites,
                    &mut targets,
                );
            }
        }
        for (partial, locals) in helper_sites {
            let entry = app.partial_local_types.entry(partial).or_default();
            for (k, ty) in locals {
                if !ty.is_unknown() && entry.get(&k).is_none_or(|prev| prev.is_unknown()) {
                    entry.insert(k, ty);
                }
            }
        }

        // Direct-helper bodies last: they are the one app-authored
        // expression the fixpoint above never touches, and typing them
        // needs the registry it produces.
        self.type_direct_helper_bodies(app);
        self.type_rails_application_body(app);

        self.publish_sidecar_untyped(app);
        self.stamp_inferred_method_signatures(app);
        app.missing_attribute_writers = attr_writes::diagnose(app, &self.classes);
        self.report_fixpoint_checks(app);
    }

    /// Type the bodies of `direct :name do |…| … end` helpers, with the
    /// block parameters seeded from the helper's own CALL SITES.
    ///
    /// These bodies are app source — campfire's is `route_for
    /// :user_avatar, user.avatar_token, v: user.updated_at.to_fs(:number)`
    /// — but they live in `config/routes.rb`, so nothing in the fixpoint
    /// above reaches them and every node came out with `ty: None`. The
    /// generated helper then read `(untyped user, ?untyped options) ->
    /// untyped`, and, more expensively, `routes_to_library::
    /// string_segment_demand` had no type to read for the `route_for`
    /// argument: `user_avatar_path`'s `user_id` segment kept its
    /// name-based Integer default while the only thing that ever fills
    /// it is a signed token, and spinel refused the build.
    ///
    /// The seed is the call site because that is the only evidence there
    /// is — a `direct` block declares no types, and its parameter is
    /// whatever the views hand it (`fresh_user_avatar_path(@user)`,
    /// `(Current.user)`, `(member)`: all `User`). Same rule, and the
    /// same reason, as the `string_segment_demand` this feeds.
    ///
    /// Runs AFTER the fixpoint: the call sites are in views and helper
    /// bodies, and their types are exactly what the fixpoint spent its
    /// rounds establishing.
    /// Type `config/application.rb`'s methods.
    ///
    /// `App::rails_application` is a `LibraryClass` that EMITS — the
    /// app's own `Rails::Application` subclass, reparented at ingest —
    /// but it is not in `app.library_classes`, so the fixpoint above
    /// walks every other app-authored body and not this one. Its
    /// receivers stayed `Var`, and a pass that grounds by receiver type
    /// had nothing to ground: campfire's
    /// `ENV["APP_VERSION"].presence || ENV["GIT_REVISION"].presence ||
    /// "0"` reached spinel with the dynamic `presence` intact and
    /// compiled to `undefined method 'presence' for an instance of
    /// String`. Spinel KNEW the receiver was a String; we were the ones
    /// who had not looked.
    ///
    /// Solo, after the fixpoint, for the same reason
    /// `type_direct_helper_bodies` is: nothing calls these methods from
    /// inside the app (they are reached through the `Rails.application`
    /// shim), so there are no call sites to unify and no return the
    /// registry is waiting on — they need the registry, not the other
    /// way round.
    fn type_rails_application_body(&mut self, app: &mut App) {
        let Some(lc) = &mut app.rails_application else { return };
        let ctx = Ctx {
            self_ty: Some(Ty::Class { id: lc.name.clone(), args: vec![].into() }),
            ..Ctx::default()
        };
        let typer = self.body_typer();
        for method in lc.methods_mut() {
            typer.analyze_expr(&mut method.body, &ctx);
        }
    }

    fn type_direct_helper_bodies(&mut self, app: &mut App) {
        if app.routes.direct_helpers.is_empty() {
            return;
        }
        // stem -> positional argument types, by index, unioned across
        // call sites. `_path` and `_url` are the same helper.
        let stems: Vec<Symbol> =
            app.routes.direct_helpers.iter().map(|d| d.name.clone()).collect();
        let mut seeds: HashMap<Symbol, Vec<Ty>> = HashMap::default();
        {
            let mut collect = |e: &crate::expr::Expr| {
                fn walk(
                    e: &crate::expr::Expr,
                    stems: &[Symbol],
                    out: &mut HashMap<Symbol, Vec<Ty>>,
                ) {
                    // Bare, or through `Rails.application.routes.url_helpers`
                    // (a model's spelling).
                    if let ExprNode::Send { recv, method, args, .. } = &*e.node
                        && recv.as_ref().is_none_or(crate::lower::controller_to_library::rewrites::is_rails_url_helpers_chain)
                    {
                        let m = method.as_str();
                        let stem = m
                            .strip_suffix("_path")
                            .or_else(|| m.strip_suffix("_url"))
                            .unwrap_or("");
                        if let Some(s) = stems.iter().find(|s| s.as_str() == stem) {
                            let slot = out.entry(s.clone()).or_default();
                            // Positionals only — a trailing kwargs hash
                            // is the options half the block takes last.
                            for (i, a) in args
                                .iter()
                                .filter(|a| {
                                    !matches!(&*a.node, ExprNode::Hash { kwargs: true, .. })
                                })
                                .enumerate()
                            {
                                let Some(t) = a.ty.clone() else { continue };
                                // An UNTYPED call site is absence of
                                // evidence, not evidence of untyped.
                                // Unioning it in would poison the seed:
                                // an `Untyped` arm ABSORBS dispatch, so
                                // `User | Untyped | Nil` answers
                                // `Untyped` for every method — which is
                                // exactly what campfire produced.
                                // MEASURED there: of eight call sites,
                                // five carry a clean `User`/`User | Nil`
                                // and two carry `Untyped`
                                // (`_direct.html.erb`'s `members =
                                // ….presence || [ … ]`), and unfiltered
                                // those two decided the whole seed.
                                // Same predicate the refined action
                                // bindings use.
                                if t.is_open() || !is_clean_binding(&t) {
                                    continue;
                                }
                                if slot.len() <= i {
                                    slot.resize(i + 1, Ty::Bottom);
                                }
                                slot[i] = crate::analyze::body::union_of(slot[i].clone(), t);
                            }
                        }
                    }
                    e.node.for_each_child(&mut |c| walk(c, stems, out));
                }
                walk(e, &stems, &mut seeds);
            };
            // Hook bodies, views and tests: a helper only a test calls
            // (`reply_path(comments(:one))`) is seeded by that test.
            crate::lower::for_each_forwarding_body_ref(app, &mut collect);
        }

        let mut helpers = std::mem::take(&mut app.routes.direct_helpers);
        for helper in &mut helpers {
            let mut local_bindings: HashMap<Symbol, Ty> = HashMap::default();
            // The LAST parameter is Rails' always-supplied options hash,
            // never one of the helper's own arguments — see
            // `dialect::DirectHelper`. Bind it as the hash it is so a
            // body that reads it dispatches, and map the rest
            // positionally onto what the call sites pass.
            let arity = helper.params.len();
            for (i, p) in helper.params.iter().enumerate() {
                if i + 1 == arity {
                    local_bindings.insert(
                        p.clone(),
                        Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) },
                    );
                    continue;
                }
                if let Some(t) = seeds.get(&helper.name).and_then(|v| v.get(i)) {
                    if !matches!(t, Ty::Bottom) {
                        local_bindings.insert(p.clone(), t.clone());
                    }
                }
            }
            let ctx = Ctx {
                self_ty: None,
                lexical_self: None,
                ivar_bindings: HashMap::default(),
                local_bindings,
                tuple_flow: Default::default(),
                class_objects: Default::default(),
                query_class_objects: Default::default(),
                call_site_params: Default::default(),
                unseen_params: Default::default(),
                constants: Default::default(),
                annotate_self_dispatch: false,
                in_view: false, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
                view_name: None,
            };
            self.body_typer().analyze_expr(&mut helper.body, &ctx);
        }
        app.routes.direct_helpers = helpers;
    }

    /// The methods whose settled body can answer a value nobody typed (`h["lang"] || :en`) that the registry left out:
    /// the harvest drops that arm to end its rounds (`harvest_return`), and dispatch goes on reading the typed ones.
    fn returns_beyond_registry(&self, app: &App) -> BTreeSet<(ParamKey, Option<usize>)> {
        let methods = app.library_classes.iter().map(|lc| (&lc.name, lc.methods().collect::<Vec<_>>()))
            .chain(app.test_modules.iter().map(|module| (&module.name, module.helpers.iter().collect())));
        let mut out = BTreeSet::new();
        for (owner, methods) in methods {
            let Some(registered) = self.classes.get(owner) else { continue };
            for &method in methods.iter().filter(|m| m.signature.is_none()) {
                let table = match method.receiver {
                    MethodReceiver::Instance => &registered.instance_methods,
                    MethodReceiver::Class => &registered.class_methods,
                };
                let registered = table.get(&method.name);
                if registered.is_some_and(|t| !matches!(t, Ty::Fn(_)) && !t.has_unknown_arm())
                    && self.method_return_ty(owner, method).is_some_and(|t| t.has_unknown_arm())
                    || registered == Some(&Ty::Nil) && answers_written_ivar(method, methods.iter().copied())
                {
                    out.insert(((owner.clone(), method.name.clone(), method.receiver), None));
                }
            }
        }
        out
    }

    fn method_above(&self, key: &ParamKey, defined: &HashSet<ParamKey>) -> Option<ParamKey> {
        fn from(classes: &HashMap<ClassId, ClassInfo>, at: &ClassId, wanted: &dyn Fn(&ClassId) -> bool, depth: usize) -> Option<ClassId> {
            let info = classes.get(at).filter(|_| depth < 32)?;
            // A module's own includes stand between it and the superclass
            info.includes.iter().rev().chain(&info.parent).find_map(|above| {
                if wanted(above) { Some(above.clone()) } else { from(classes, above, wanted, depth + 1) }
            })
        }
        let named = |class: &ClassId| (class.clone(), key.1.clone(), key.2);
        from(&self.classes, &key.0, &|class| *class != key.0 && defined.contains(&named(class)), 0).map(|class| named(&class))
    }

    // Not after the signatures are stamped: until then, one a method has is its author's.
    fn publish_sidecar_untyped(&mut self, app: &mut App) {
        if !app.pins_unresolved_params {
            return;
        }
        let sent = sent_calls(app);
        let methods = || {
            app.library_classes
                .iter()
                .flat_map(|lc| lc.methods().map(move |m| (&lc.name, m)))
                .chain(app.models.iter().flat_map(|model| model.methods().map(move |m| (&model.name, m))))
        };
        let mut uncalled: crate::det::HashSet<ParamKey> = crate::det::HashSet::default();
        for (owner, m) in methods().filter(|(owner, m)| !m.params.is_empty() && !is_called(&sent, owner, m)) {
            let key = (owner.clone(), m.name.clone(), m.receiver);
            // Not one its author or its default types: what it passes on is known, though nothing calls it
            let typed = |p: &crate::dialect::Param| p.default.as_ref().and_then(|d| d.ty.as_ref()).is_some_and(|ty| *ty != Ty::Nil && !ty.has_unknown_arm());
            let declared = m.signature.is_some() || app.rbs_signatures.get(owner).is_some_and(|methods| methods.contains_key(&m.name));
            let open = m.params.iter().enumerate().filter(|(_, p)| !declared && !typed(p));
            self.sidecar_slots.slots.extend(open.map(|(i, _)| (key.clone(), i)));
            uncalled.insert(key);
        }
        let tables = self.unify_memo.tables(|| (Self::param_shapes(app), Self::defined_methods(app)));
        for (owner, m) in methods() {
            let own = (owner.clone(), m.name.clone(), m.receiver);
            let mut supers: Vec<(usize, LooseArgs)> = Vec::new();
            visit_exprs(&m.body, &mut |e| {
                if let ExprNode::Super { args, .. } = &*e.node {
                    supers.push(super_args(args.as_deref(), &own, &m.params));
                }
            });
            if supers.iter().any(|(_, loose)| !loose.is_empty())
                && let Some(above) = self.method_above(&own, &tables.1)
            {
                let shape = tables.0.get(&above).map(|shape| shape.slots.as_slice());
                supers.iter().for_each(|(positional, loose)| self.sidecar_slots.note(&above, shape, *positional, loose));
            }
        }
        self.sidecar_slots.settle();
        let SidecarSlots { slots, elements, .. } = std::mem::take(&mut self.sidecar_slots);
        let marked: BTreeSet<_> = slots.iter().chain(&elements).map(|(key, i)| (key.clone(), Some(*i))).collect();
        let marked = forwarded_from_uncalled(app, marked, self.returns_beyond_registry(app), true);
        let declared: crate::det::HashSet<ParamKey> = methods()
            .filter(|(_, m)| m.signature.is_some())
            .map(|(owner, m)| (owner.clone(), m.name.clone(), m.receiver))
            .collect();
        let by_author = |key: &ParamKey| declared.contains(key) || app.rbs_signatures.get(&key.0).is_some_and(|methods| methods.contains_key(&key.1));
        app.sidecar_untyped = marked
            .into_iter()
            // Not an uncalled method's own, which nothing passes a value: its default still types it.
            .filter(|(key, slot)| !by_author(key) && !(slot.is_some() && uncalled.contains(key)))
            .filter_map(|(key, slot)| {
                let within = slot.is_some_and(|i| !slots.contains(&(key.clone(), i)) && elements.contains(&(key.clone(), i)));
                let name = match slot {
                    Some(i) => Some(tables.0.get(&key)?.slots.get(i)?.0.clone()),
                    None => None,
                };
                Some(((key.0, key.1, key.2, name), if within { crate::app::Untyped::Elements } else { crate::app::Untyped::Whole }))
            })
            .collect();
    }

    /// Post-fixpoint: write what inference discovered into the
    /// `MethodDef.signature` of library methods and source test helpers, so the
    /// emitted RBS carries it (`errors_for: (Comment | Story | …) ->
    /// String?` instead of `(untyped) -> untyped`) and AOT targets can
    /// dispatch inside the body. Self-describing IR: the body typer
    /// already consumed these seeds during the fixpoint; this records
    /// the same fact where emitters read it.
    ///
    /// **This used to be scoped to helper modules**, on the reasoning
    /// that the view→helper channel is where params have no other
    /// typing source. That left every other plain class emitting a
    /// fully-`untyped` sidecar even though the analyzer had the shapes
    /// all along — lobsters' `CandidateId#to_s` registered as `String`
    /// in `self.classes` and shipped as `() -> untyped`, and the
    /// resulting poly `.to_s` widened a `Hash[String, String]` far
    /// enough downstream to produce two C errors. The registry is the
    /// same answer call sites resolve against, so sourcing the return
    /// from it keeps the sidecar and dispatch from disagreeing.
    ///
    /// Three things it will not do:
    ///
    /// * **Clobber an existing signature** (RBS-derived, façade, or
    ///   author-written). Hand-written wins, as everywhere else.
    /// * **Stamp `initialize`.** Its body type is whatever the last
    ///   assignment happened to be; `new` answers the class. Leaving it
    ///   unstamped renders the untyped fallback, which is true.
    /// * **Stamp when it learned nothing.** All-`Var` params and a
    ///   `Var`/`Untyped`/absent return render exactly what the untyped
    ///   fallback renders, so skipping keeps the output byte-identical
    ///   rather than routing it through a second code path.
    fn stamp_inferred_method_signatures(&self, app: &mut App) {
        let declared_sigs = app.rbs_signatures.clone();
        let declared = |owner: &ClassId, method: &crate::dialect::MethodDef| -> Option<Ty> {
            let sig = declared_sigs.get(owner)?.get(&method.name)?;
            let sig = resolve_bare_indifferent_ty(sig, owner.0.as_str(), &self.classes);
            method.accepts_rbs_parameters(&sig).then_some(sig)
        };
        // Not left to the model lowering, which types only a method's return: an author's `sig/` declaration of a model method names its parameters too.
        for model in &mut app.models {
            for item in &mut model.body {
                if let crate::dialect::ModelBodyItem::Method { method, .. } = item
                    && method.signature.is_none()
                    && let Some(sig) = declared(&model.name, method)
                {
                    method.signature = Some(sig);
                }
            }
        }
        let gradual = if app.pins_unresolved_params { forwarded_from_uncalled(app, BTreeSet::new(), self.returns_beyond_registry(app), false) } else { BTreeSet::new() };
        for (owner, methods) in app.library_classes.iter_mut().map(|lc| (lc.name.clone(), lc.methods_mut().collect::<Vec<_>>()))
            .chain(app.test_modules.iter_mut().map(|module| (module.name.clone(), module.helpers.iter_mut().collect()))) {
            let registered = self.classes.get(&owner);
            for method in methods {
                if method.signature.is_some() {
                    continue;
                }
                if method.name.as_str() == "initialize" {
                    continue;
                }
                let table = registered.map(|ci| match method.receiver {
                    crate::dialect::MethodReceiver::Instance => &ci.instance_methods,
                    crate::dialect::MethodReceiver::Class => &ci.class_methods,
                });
                // Not the call sites' types over an author's `sig/` declaration: a method no site reaches would read `untyped` where the author wrote the type.
                // A rejected singleton must not pick up its namesake's
                // instance-only declaration from the shared lookup slot.
                let instance_only = method.receiver == crate::dialect::MethodReceiver::Class
                    && app.rbs_instance_methods.get(&owner).is_some_and(|names| names.contains_key(&method.name));
                if !instance_only && let Some(sig) = declared(&owner, method) {
                    method.signature = Some(sig);
                    continue;
                }
                let key = (owner.clone(), method.name.clone(), method.receiver);
                let inferred = self.inferred_params.get(&key);
                let has_params = inferred
                    .is_some_and(|v| !v.iter().all(|t| matches!(t, Ty::Var { .. })));
                let gradual_ret = gradual.contains(&(key.clone(), None));

                // The registry first: `harvest_returns_to_registry`
                // already walked this class and wrote the answer every
                // call site resolves against. `effective_return_ty` is
                // the fallback for a method the harvest skipped (a
                // scope-shaped class method takes an early `continue`
                // there).
                let ret = table
                    .and_then(|t| t.get(&method.name))
                    .filter(|t| !matches!(t, Ty::Fn(_)))
                    .cloned()
                    .or_else(|| effective_return_ty(&method.body))
                    .filter(|t| !matches!(t, Ty::Var { .. } | Ty::Untyped))
                    .filter(|_| !gradual_ret);

                if !has_params && ret.is_none() {
                    continue;
                }

                // Class-side `new` answers `Ty::SelfInstance` so inherited
                // factories stay receiver-dependent in the registry. The
                // MethodDef signature is what RBS emit reads. On a
                // singleton method it keeps SelfInstance: RBS spells it
                // `instance`, which is what Ruby answers (`Child.make` is
                // a Child), where the owner would type it as a Widget.
                // Elsewhere emit refuses a bare SelfInstance, so it is
                // pinned to the owner the method is stamped on (the
                // concrete shape `concern_class_methods` requires).
                let owner_ty = match method.receiver {
                    crate::dialect::MethodReceiver::Class => Ty::SelfInstance,
                    crate::dialect::MethodReceiver::Instance => {
                        Ty::Class { id: owner.clone(), args: Vec::new().into() }
                    }
                };

                let params: Vec<crate::ty::Param> = method
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        // Not the slot's own position alone: the second
                        // and later varargs of a call land on positions
                        // past it, so `Utils.silence_stream(STDOUT,
                        // STDERR)` once declared `*STDERR streams`.
                        let ty = if gradual.contains(&(key.clone(), Some(i))) {
                            Ty::Untyped
                        } else if p.rest {
                            rest_element(inferred.map(|v| v.get(i..).unwrap_or_default()).unwrap_or_default())
                        } else {
                            param_ty_with_default(inferred.and_then(|v| v.get(i)).cloned(), p.default.as_ref(), self.defaulted(&key, i, param_keyword(p)))
                                .unwrap_or(Ty::Untyped)
                                .subst_self(&owner_ty)
                        };
                        // Kind must survive verbatim: the untyped
                        // fallback this replaces is kind-aware, and a
                        // `*streams` rendered positionally makes the
                        // sig disagree with the def. `Param::ty_kind` is
                        // the one copy of that rule.
                        crate::ty::Param { name: p.name.clone(), ty: ty.into(), kind: p.ty_kind() }
                    })
                    .collect();
                let mut ret = ret.unwrap_or(Ty::Untyped).subst_self(&owner_ty);
                // A factory that answers both `new` (receiver-dependent)
                // and the owner by name (`Probe.config` reading back the
                // same class) names the owner twice: `instance | Owner`.
                // The owner already covers the receiver's own instance,
                // so the union settles on it.
                if let Ty::Union { variants } = &ret {
                    let owner_named = variants.iter().any(|v| matches!(v, Ty::Class { id, .. } if *id == owner));
                    if owner_named && variants.iter().any(|v| matches!(v, Ty::SelfInstance)) {
                        let kept: Vec<Ty> = variants.iter().filter(|v| !matches!(v, Ty::SelfInstance)).cloned().collect();
                        ret = if kept.len() == 1 { kept.into_iter().next().unwrap() } else { Ty::Union { variants: kept.into() } };
                    }
                }
                method.signature = Some(Ty::Fn(Box::new(FnTy {
                    params: params.into(),
                    block: None,
                    ret: std::sync::Arc::new(ret),
                    effects: method.effects.clone(),
                })));
            }
        }
    }

    /// Type each app constant value. Rubydex already owns the constant
    /// names and their lexical resolution, so source reads use its
    /// `DeclarationId` to find these inferred types. The bare-name map
    /// remains only for generated expressions without Ruby source.
    /// The rounds continue until no value changes, so `B = A` can use
    /// the value of `A` from the round before.
    fn build_constant_registry(
        &mut self,
        app: &App,
    ) -> (HashMap<Symbol, Ty>, IdentityHashMap<DeclarationId, Ty>) {
        // Ingest can move a constant to another IR owner: a file-level
        // constant goes to the first class of its file. The declaration
        // ID comes from the source position, not from the owner.
        let declaration_id = |name: &Symbol, value: &Expr| {
            self.const_resolver.constant_declaration(value.span, name.as_str())
        };
        // (defining class, last-segment name, Rubydex ID, value,
        // eligible for the production generated-expression fallback).
        let mut entries: Vec<(Ty, Symbol, Option<DeclarationId>, Expr, bool)> = Vec::new();
        let mut push_const = |self_ty: Ty, expr: &Expr| {
            if let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node {
                if let Some(last) = path.last() {
                    let id = declaration_id(last, value);
                    entries.push((self_ty, last.clone(), id, value.clone(), true));
                }
            }
        };
        let structs_kept = app.struct_constants_kept();
        for model in &app.models {
            for item in &model.body {
                if let ModelBodyItem::Unknown { expr, .. } = item
                    && !model.constant_as_class(item).is_some_and(|id| structs_kept.contains(&id))
                {
                    push_const(Ty::Class { id: model.name.clone(), args: vec![].into() }, expr);
                }
            }
        }
        for controller in &app.controllers {
            for item in &controller.body {
                if let ControllerBodyItem::Unknown { expr, .. } = item {
                    push_const(Ty::Class { id: controller.name.clone(), args: vec![].into() }, expr);
                }
            }
        }
        // An initializer's top-level constant (`ingest::boot_program`), assigned once at boot.
        for stmt in &app.boot_program {
            push_const(Ty::Class { id: ClassId(Symbol::from("Object")), args: vec![].into() }, stmt);
        }
        // Library classes carry theirs on a FIELD rather than as an
        // `Unknown` body item, so they need their own arm — and without it
        // every constant a CONCERN or a HELPER declares was invisible here.
        // That is not a rare corner: campfire keeps `CONNECTION_TTL` in
        // `Membership::Connectable`, `PAGE_SIZE` in `Message::Pagination`,
        // `REACTIONS` in `EmojiHelper` and `VERSIONS` in `AllowBrowser`,
        // and every read of the four fell to the `Ty::Class { id:
        // ConstName }` fallback — so `CONNECTION_TTL.ago` asked for `ago`
        // on a class named CONNECTION_TTL, `count > PAGE_SIZE` compared an
        // Int to one, and the two `each`es iterated one. Five of the
        // emit's type errors, one missing loop.
        for lc in &app.library_classes {
            // A file of constants alone writes them at the top level.
            let owner = if lc.is_file_constants() { ClassId(Symbol::from("Object")) } else { lc.name.clone() };
            for (name, value) in lc.constants() {
                let self_ty = Ty::Class { id: owner.clone(), args: vec![].into() };
                let id = declaration_id(name, value).or_else(|| {
                    matches!(lc.origin, Some(crate::dialect::LibraryClassOrigin::DataFactory { .. }))
                        .then(|| {
                            rubydex::model::ids::declaration_id_from_lookup_name(&format!(
                                "{}::{}",
                                owner.0.as_str(),
                                name.as_str()
                            ))
                        })
                });
                entries.push((self_ty, name.clone(), id, value.clone(), true));
            }
        }
        // `setup do |t| LABEL = t.option(…) end` in a class body
        // declares LABEL in the class, the block's cref, as Sorbet
        // reads it.
        // Whether the block runs is the call's business: the emitted body
        // makes the same call, so a read before it ran raises as the source
        // does. Not a bare name of the class, so no generated-expression
        // fallback.
        fn block_const_writes<'e>(call: &'e Expr, out: &mut Vec<(&'e Symbol, &'e Expr)>) {
            let ExprNode::Send { block: Some(block), .. } = &*call.node else { return };
            let ExprNode::Lambda { body, .. } = &*block.node else { return };
            let stmts = match &*body.node {
                ExprNode::Seq { exprs } => exprs.as_slice(),
                _ => std::slice::from_ref(body),
            };
            for stmt in stmts {
                match &*stmt.node {
                    ExprNode::Assign { target: LValue::Const { path }, value } => {
                        if let [name] = path.as_slice() {
                            out.push((name, value));
                        }
                    }
                    ExprNode::Send { .. } => block_const_writes(stmt, out),
                    _ => {}
                }
            }
        }
        let class_body_calls = app
            .models
            .iter()
            .flat_map(|m| m.body.iter().filter_map(move |item| match item {
                ModelBodyItem::Unknown { expr, .. } => Some((&m.name, expr)),
                _ => None,
            }))
            .chain(app.controllers.iter().flat_map(|c| c.body.iter().filter_map(move |item| match item {
                ControllerBodyItem::Unknown { expr, .. } => Some((&c.name, expr)),
                _ => None,
            })))
            .chain(app.library_classes.iter().flat_map(|lc| lc.calls().map(move |call| (&lc.name, call))));
        for (owner, call) in class_body_calls {
            let mut writes = Vec::new();
            block_const_writes(call, &mut writes);
            for (name, value) in writes {
                let self_ty = Ty::Class { id: owner.clone(), args: vec![].into() };
                entries.push((self_ty, name.clone(), declaration_id(name, value), value.clone(), false));
            }
        }
        // Original source tests use the same DeclarationId contract.
        // Their constants participate in the value fixpoint, but must
        // not change the bare-name fallback used by production views.
        for module in &app.test_modules {
            for (owner, constants) in std::iter::once((&module.name, module.constants.iter().collect::<Vec<_>>()))
                .chain(module.inner_classes.iter().map(|inner| (&inner.name, inner.constants().collect())))
            {
                for (name, value) in constants {
                    let self_ty = Ty::Class { id: owner.clone(), args: vec![].into() };
                    entries.push((self_ty, name.clone(), declaration_id(name, value), value.clone(), false));
                }
            }
        }
        // `ALL = [LOW = Level.new(…), HIGH = …].freeze` declares
        // LOW and HIGH in ALL's scope when ALL's value runs, and the
        // emitted value runs those writes where the source does. Only a
        // write the value always evaluates counts: an array or hash
        // element, a call's receiver or argument, a cast, a chained write.
        // One in a block, a branch or a lambda may never run. Ingest
        // desugars `a&.f(X = 1)` to `a && a.f(X = 1)`, so a safe-navigated
        // call's arguments sit under a branch and are not walked.
        fn nested_const_writes<'e>(value: &'e Expr, out: &mut Vec<(&'e Symbol, &'e Expr)>) {
            match &*value.node {
                ExprNode::Assign { target: LValue::Const { path }, value: inner } => {
                    if let [name] = path.as_slice() {
                        out.push((name, inner));
                    }
                    nested_const_writes(inner, out);
                }
                ExprNode::Array { elements, .. } => elements.iter().for_each(|e| nested_const_writes(e, out)),
                ExprNode::Hash { entries, .. } => entries.iter().for_each(|(k, v)| {
                    nested_const_writes(k, out);
                    nested_const_writes(v, out);
                }),
                ExprNode::Send { recv, args, .. } => recv.iter().chain(args).for_each(|e| nested_const_writes(e, out)),
                ExprNode::Cast { value: inner, .. } | ExprNode::Splat { value: inner } => nested_const_writes(inner, out),
                _ => {}
            }
        }
        let mut nested = Vec::new();
        for (self_ty, _, _, value, eligible) in &entries {
            let mut writes = Vec::new();
            nested_const_writes(value, &mut writes);
            for (name, inner) in writes {
                nested.push((self_ty.clone(), name.clone(), declaration_id(name, inner), inner.clone(), *eligible));
            }
        }
        entries.extend(nested);

        // An admitted file-level `X = Data.define(…)` has no constant
        // value in the IR: its library class is the value. Each round
        // starts with it, so a constant built from the class
        // (`HOME = Breadcrumb.new(…)`) can read it.
        let data_classes: Vec<(DeclarationId, Ty)> = app
            .library_classes
            .iter()
            .filter_map(|lc| {
                let span = lc.data_define()?.1;
                let ty = self.data_factories.get(&span)?;
                Some((
                    rubydex::model::ids::declaration_id_from_lookup_name(lc.name.0.as_str()),
                    ty.clone(),
                ))
            })
            .collect();
        let mut ambiguous: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
        let seeded = || -> IdentityHashMap<DeclarationId, Ty> { data_classes.iter().cloned().collect() };
        let (mut map, mut resolved) = self.settled_constants.take().unwrap_or_else(|| (HashMap::default(), seeded()));
        // Each round can type one more link of a `B = A` chain, so n
        // values need at most n + 1 rounds when no value changes after
        // it is typed. A cycle (`A = B`, `B = A`) never types and stays
        // unknown, and the read reports it. The bound also stops values
        // that change on each round.
        for _ in 0..=entries.len() {
            let mut next: HashMap<Symbol, Ty> = HashMap::default();
            let mut next_resolved = seeded();
            let shared = body::ConstScope::global(map.clone());
            let typer = BodyTyper::new(&self.classes)
                .with_inquirers(&self.inquirers)
                .with_i18n(&self.i18n, &self.helper_modules)
                .with_typed_constants(&resolved)
                .with_data_factories(&self.data_factories);
            let typer = if let Some(index) = self.strict_descendants_index.as_ref() {
                typer.with_strict_descendants(index)
            } else {
                typer
            };
            let typer = typer.with_class_factories(&self.class_factories).with_ractor_lowered(self.ractor_lowered).with_native_object_extend(self.native_object_extend).with_app_defines_as_json(self.app_defines_as_json).with_app_defines_custom_is_a(self.app_defines_custom_is_a);
            let typer = if self.source_indexed { typer.with_const_resolver(self.const_resolver.clone()) } else { typer };
            for (self_ty, name, id, value, production) in entries.iter_mut() {
                let ctx = Ctx {
                    self_ty: Some(self_ty.clone()),
                    lexical_self: None,
                    ivar_bindings: HashMap::default(),
                    local_bindings: HashMap::default(),
                    tuple_flow: Default::default(),
                    class_objects: Default::default(),
                    query_class_objects: Default::default(),
                    call_site_params: Default::default(),
                    unseen_params: Default::default(),
                    constants: shared.clone(),
                    annotate_self_dispatch: false,
                    in_view: false, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
                    view_name: None,
                };
                let ty = typer.analyze_expr(value, &ctx);
                if matches!(ty, Ty::Var { .. }) {
                    continue;
                }
                if let Some(id) = id {
                    next_resolved.insert(*id, ty.clone());
                }
                if !*production || ambiguous.contains(name) {
                    continue;
                }
                match next.get(name) {
                    Some(prev) if *prev != ty => {
                        ambiguous.insert(name.clone());
                    }
                    _ => {
                        next.insert(name.clone(), ty);
                    }
                }
            }
            for name in &ambiguous {
                next.remove(name);
            }
            if next == map && next_resolved == resolved {
                break;
            }
            map = next;
            resolved = next_resolved;
        }
        self.settled_constants = Some((map.clone(), resolved.iter().map(|(id, ty)| (*id, ty.clone())).collect()));
        // These source-declared constants have modeled factory-generated
        // object methods even though their initializer is not a retained class.
        for constant in app.generated_helper_methods.keys() {
            resolved.insert(
                rubydex::model::ids::declaration_id_from_lookup_name(constant.0.as_str()),
                Ty::Class { id: constant.clone(), args: vec![].into() },
            );
        }
        (map, resolved)
    }

    /// Records a class whose bodies a pass rewrote outside its frontier, for
    /// both caches that reuse what its bodies gave.
    fn note_retyped(&mut self, class: &ClassId) {
        for retyped in [&mut self.retyped_since_unify, &mut self.retyped_since_survey].into_iter().flatten() {
            retyped.insert(class.clone());
        }
    }

    /// One full typing pass over the whole app. Extracted from
    /// `analyze` so the fixpoint loop above can re-invoke it after
    /// each registry refinement. The Rails-aware orchestration
    /// (controller→view ivar channel, before_action seeding,
    /// per-model two-pass ivar discovery, partial locals threading)
    /// stays internal to this method; the fixpoint just calls it.
    fn run_typing_passes(
        &mut self,
        app: &mut App,
        dynamic_render_ivars: &crate::det::HashSet<Symbol>,
        existing_view_names: &crate::det::HashSet<Symbol>,
        module_methods: &HashMap<ClassId, Vec<MethodDef>>,
        module_includes: &HashMap<ClassId, Vec<ClassId>>,
        parent_link_by_name: &HashMap<ClassId, Option<ClassId>>,
        mode: TypingMode<'_>,
    ) {
        // Source-backed constant reads use Rubydex declaration IDs.
        // A bare-name fallback remains for generated expressions without
        // a Ruby source reference. Built in either mode: a views pass
        // stamps templates against the same constant scope the
        // production bodies were typed with.
        self.refresh_strict_descendants_index();
        let (fallback, resolved_values) = crate::timings::phase("typing: constants", || {
            self.build_constant_registry(app)
        });
        self.typed_constants = resolved_values;
        let global_constants = body::ConstScope::global(fallback);
        match mode {
            TypingMode::Production { dirty } => {
                let moved = self.type_action_names(app, &global_constants);
                let widened: Option<crate::det::HashSet<ClassId>> = dirty
                    .filter(|d| moved.iter().any(|class| !d.contains(class)))
                    .map(|d| d.iter().cloned().chain(moved).collect());
                let dirty = widened.as_ref().or(dirty);
                match (dirty, self.retyped_since_unify.as_mut()) {
                    (Some(d), Some(retyped)) => retyped.extend(d.iter().cloned()),
                    (None, _) => self.retyped_since_unify = None,
                    (Some(_), None) => {}
                }
                self.type_production_bodies(
                    app,
                    dynamic_render_ivars,
                    existing_view_names,
                    module_methods,
                    module_includes,
                    parent_link_by_name,
                    &global_constants,
                    dirty,
                );
            }
            TypingMode::ViewsAndTests => {
                debug_assert!(self.view_seeds.is_some());
                self.type_views_and_tests(app, &global_constants);
            }
        }
    }

    /// The production half: models, controllers and library classes,
    /// plus the controller/mailer→view channel their bodies feed.
    /// Handed to the views half through `Analyzer::view_seeds`.
    ///
    /// `dirty`, when present, names the classes whose bodies this pass
    /// retypes — the ones whose inference moved last round and the ones
    /// that read them, per `dirty_classes_for_retype`. Only the
    /// `analyze_expr` calls are gated: every harvest below still walks
    /// the whole app, so a class the fixpoint has finished with
    /// contributes the types the last pass wrote rather than nothing.
    #[allow(clippy::too_many_arguments)]
    fn type_production_bodies(
        &mut self,
        app: &mut App,
        dynamic_render_ivars: &crate::det::HashSet<Symbol>,
        existing_view_names: &crate::det::HashSet<Symbol>,
        module_methods: &HashMap<ClassId, Vec<MethodDef>>,
        module_includes: &HashMap<ClassId, Vec<ClassId>>,
        parent_link_by_name: &HashMap<ClassId, Option<ClassId>>,
        global_constants: &body::ConstScope,
        dirty: Option<&crate::det::HashSet<ClassId>>,
    ) {
        let upload_array_fields = self.upload_array_fields.get_or_insert_with(||
            crate::lower::controller_to_library::params::upload_array_fields(&app.controllers));
        for controller in &app.controllers {
            self.classes.entry(controller.name.clone()).or_default().upload_array_fields =
                upload_array_fields.get(&controller.name).cloned().unwrap_or_default();
        }
        // Type the actual initializer trees, not only registry clones.
        // Their lexical class references become load-time dependencies
        // when a source file's nested declarations emit into separate files.
        for class in &mut app.library_classes {
            if dirty.is_some_and(|d| !d.contains(&class.name)) {
                continue;
            }
            let ctx = Ctx {
                self_ty: Some(Ty::Class { id: class.name.clone(), args: vec![].into() }),
                constants: global_constants.clone(),
                class_side: true,
                ..Ctx::default()
            };
            for (_, value) in class.constants_mut() {
                self.body_typer().analyze_expr(value, &ctx);
            }
        }
        // Controller→view ivar channel: as each action is analyzed, we harvest
        // the ivars it sets and key them by the view that action renders.
        // When we reach the view pass below, the view's Ctx is seeded from
        // this map so `@article.title` in `articles/show.html.erb` types
        // against the `@article` bound in `ArticlesController#show`.
        let mut action_ivars_by_view: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();
        let models_by_ivar =
            ivar_set::models_by_conventional_ivar(app.models.iter().map(|m| &m.name));
        // Sibling record of the same channel, persisted onto
        // `App::view_feeders`: which controllers feed each view. Filled
        // wherever ivars flow view-ward (action targets below, effective
        // layouts, then closed over renderer→partial edges) so a view-side
        // diagnostic can be traced to the controller that seeded — or
        // failed to seed — its context.
        let mut view_feeders: HashMap<Symbol, BTreeSet<ClassId>> = HashMap::default();
        // Persisted onto `App::controller_resolutions`: the chained
        // filter list (with provenance) + effective layout that Phase B
        // resolves per controller — the same data the ivar seeding
        // consumes, kept instead of discarded so trace/attribution
        // consumers don't re-derive the ancestor walk.
        let mut controller_resolutions: HashMap<ClassId, crate::app::ControllerResolution> =
            HashMap::default();

        // Content-partial channel: the `render partial: @above` idiom.
        // `dynamic_render_ivars` is the set of ivars any view renders
        // dynamically (`@above`); `content_partial_ivars` keys a
        // partial view name (`home/_for_domain`) to the union of ivars
        // from every action that names it (`@above = 'for_domain'`).
        // Built during Pass B, consumed when seeding partials below.
        // The two sets are computed once in `analyze` and reused every
        // round — they do not depend on the refined registry.
        let mut content_partial_ivars: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();

        // Per-controller metadata captured during Pass A so Pass B
        // (below) can resolve parent-class filters + action bindings
        // without an inner re-borrow of `app.controllers`. Restructured
        // from a single loop to a two-phase loop because Rails'
        // `before_action :authenticate_user` on ApplicationController
        // applies to every subclass controller's actions — and the
        // target method (`authenticate_user`) is defined on the
        // parent, so resolving the seeded ivars (`@user = ...`)
        // requires looking up the parent's typed action bodies. The
        // first loop types each controller in isolation (no parent
        // inheritance), then the second loop walks the parent chain
        // using the captured metadata.
        struct ControllerMeta {
            self_ty: Ty,
            /// This controller's own segment of the filter chain in
            /// registration order, each entry tagged with the class or
            /// concern module that declared it. All kinds — the seeding
            /// paths read only Before/Around; the persisted
            /// `App::controller_resolutions` chain keeps After/Skip.
            sourced_filters: Vec<(Filter, ClassId)>,
            action_bindings: HashMap<Symbol, HashMap<Symbol, Ty>>,
            /// Typed body per method name — own actions/private helpers,
            /// block-filter bodies, and directly mixed-in concern
            /// methods. The body-carrying twin of `action_bindings`
            /// (same keys, unconditionally populated even when a
            /// method's OWN direct writes are empty, since a method
            /// like `authorize` — no direct `@x = ...` of its own —
            /// still needs its body on hand as a resolution target for
            /// [`collect_transitive_filter_ivars`] to walk *into*).
            /// Consumed only by Phase B's `chained_bodies` table.
            action_bodies: HashMap<Symbol, Expr>,
            /// Per-method effect sets (own actions + concern methods
            /// typed against this controller's self), for the persisted
            /// chain's per-hop effects.
            action_effects: HashMap<Symbol, EffectSet>,
            class_constants: body::ConstScope,
        }
        let mut meta_by_name: HashMap<ClassId, ControllerMeta> = HashMap::default();
        let mut action_meta_cache: HashMap<
            ClassId,
            (HashMap<Symbol, HashMap<Symbol, Ty>>, HashMap<Symbol, Expr>),
        > = HashMap::default();
        // Parent links and concern-module tables are cloned once in
        // `analyze` and reused every round — they do not depend on the
        // refined registry.

        self.analyze_class_configuration(&mut app.controllers);

        // Models do not read `controller_ivar_env`. Type and harvest
        // each one before controllers so a round carries model returns
        // into controller bodies. Dispatch reads the registry.
        let _typing_models = crate::timings::begin("typing: models");
        let superclasses = class_state::superclasses(app);
        let module_writes = instance_variables_of_modules(app);
        let structs_kept = app.struct_constants_kept();
        for model in &mut app.models {
            // A model the round did not move feeds nothing but the
            // registry, and the harvest at the top of the round already
            // wrote what its (unchanged) trees say. Nothing below is a
            // seed anyone else reads, so the whole body is skippable.
            if dirty.is_some_and(|d| !d.contains(&model.name)) {
                continue;
            }
            // Seed class ivars for the body-typer. Three shapes in play:
            // 1. `@attributes` — the legacy Hash-storage access path
            //    (some transpiled patterns still use it).
            // 2. Per-schema-column ivars (`@title`, `@body`, ...) — the
            //    typed-field representation. `attr_accessor :title, ...`
            //    in a transpiled model generates accessors that read/
            //    write these ivars, but the generated methods aren't
            //    `def` nodes so flow-sensitive typing can't discover
            //    them — seed directly from schema metadata.
            // 3. Memoization ivars (`@_comments`) — discovered by the
            //    flow-sensitive pre-pass below.
            let mut class_ivars: HashMap<Symbol, Ty> = HashMap::default();
            class_ivars.insert(
                Symbol::from("attributes"),
                Ty::Hash {
                    key: std::sync::Arc::new(Ty::Sym),
                    value: std::sync::Arc::new(Ty::Var { var: crate::ident::TyVar(0) }),
                },
            );
            for (name, ty) in &model.attributes.fields {
                // Ivar reads may observe nil before the first write;
                // union with Nil reflects that. The column's declared
                // type from schema covers the post-initialization case.
                // union_of so an already-nilable column type dedups
                // instead of nesting.
                class_ivars.insert(
                    name.clone(),
                    crate::analyze::body::union_of(ty.clone(), Ty::Nil),
                );
            }
            // `attr_accessor :edit_user_id` virtual attributes: real
            // ivars, untyped, absent from the schema. Seed as gradual
            // so a direct `@edit_user_id` read resolves (don't clobber
            // a schema column of the same name).
            for name in collect_attr_accessor_names(&model.body) {
                class_ivars.entry(name).or_insert(Ty::Untyped);
            }
            // What a module it includes writes: a `def` of that module's `included` block is the model's own, and no write
            // of the model's names the variable.
            let mut pending = self.classes.get(&model.name).map(|cls| cls.includes.clone()).unwrap_or_default();
            let mut seen = crate::det::HashSet::default();
            while let Some(id) = pending.pop() {
                if !seen.insert(id.clone()) {
                    continue;
                }
                for name in module_writes.get(&id).into_iter().flatten() {
                    class_ivars.entry(name.clone()).or_insert(Ty::Untyped);
                }
                pending.extend(self.classes.get(&id).into_iter().flat_map(|cls| cls.includes.iter().cloned()));
            }
            // A tableless model's `errors` fills `@errors`, which no source
            // line writes: unseeded, a read of it was nil alone, and
            // `@errors.blank?` folded to true. A form's subclass carries the
            // parent's `include` (`inherit_tableless_parents`).
            let tableless = !self.classes.get(&model.name).is_some_and(|cls| cls.active_record_model)
                && crate::lower::model_to_library::validations::includes_active_model_validations(model);
            if tableless {
                class_ivars.entry(Symbol::from("errors")).or_insert(Ty::Union {
                    variants: vec![Ty::Class { id: ClassId(Symbol::from("ActiveModel::Errors")), args: vec![].into() }, Ty::Nil].into(),
                });
            }

            // Phase 0: type the model's `Unknown` body items so the
            // RHS of in-class constant assignments (`FLAGGABLE_DAYS = 7`,
            // `MIN_KARMA_TO_SUGGEST = 50`, `COMMENT_REASONS = {...}`)
            // gets `value.ty` populated. Without this, the subsequent
            // const-table extraction sees `None` and the body-typer
            // falls through to `Ty::Class { id: ConstName }` for every
            // read — observable as `incompatible_binop` errors
            // (`Int > Class { MIN_KARMA }`) and `send_dispatch_failed`
            // (`days` on `Class { NEW_USER_DAYS }`).
            let const_ctx = Ctx {
                self_ty: Some(Ty::Class { id: model.name.clone(), args: vec![].into() }),
                lexical_self: None,
                ivar_bindings: class_ivars.clone(),
                local_bindings: HashMap::default(),
                tuple_flow: Default::default(),
                class_objects: Default::default(),
                query_class_objects: Default::default(),
                call_site_params: Default::default(),
                unseen_params: Default::default(),
                constants: global_constants.clone(),
                annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
            };
            for item in model.body.iter_mut() {
                if let ModelBodyItem::Unknown { expr, .. } = item {
                    self.body_typer().analyze_expr(expr, &const_ctx);
                }
            }
            // Own constants layered over the global registry (own shadows).
            let mut own_constants = extract_const_assignments(&model.body);
            for id in model.body.iter().filter_map(|item| model.constant_as_class(item)).filter(|id| structs_kept.contains(id)) {
                own_constants.remove(&Symbol::from(crate::naming::last_segment(id.0.as_str())));
            }
            let class_constants = global_constants.with_own(own_constants);

            let class_ctx = Ctx {
                self_ty: Some(Ty::Class { id: model.name.clone(), args: vec![].into() }),
                lexical_self: None,
                ivar_bindings: class_ivars.clone(),
                local_bindings: HashMap::default(),
                tuple_flow: Default::default(),
                class_objects: Default::default(),
                query_class_objects: Default::default(),
                call_site_params: Default::default(),
                unseen_params: Default::default(),
                constants: class_constants.clone(),
                annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
            };

            // Pass A: type every method body with only `@attributes`
            // seeded. Assignments inside bodies (e.g. `@_comments = ...`
            // in a memoizing getter) populate `value.ty` on those
            // assignments, which Pass B harvests.
            for scope in model.scopes_mut() {
                self.body_typer().analyze_expr(&mut scope.body, &class_ctx);
            }
            let model_name = model.name.clone();
            for method in model.methods_mut() {
                self.analyze_method_with_defaults(&class_ctx, &model_name, method, true);
            }

            // Pass B: gather every ivar assignment across the model's
            // methods. Each discovered `@x = value` seeds the ivar's
            // type for the second typing pass, so reads that occur
            // *before* the assignment lexically (e.g. the left side of
            // `@x ||= ...` lowered to `@x || (@x = ...)`) still resolve
            // cleanly.
            let methods: Vec<&crate::dialect::MethodDef> = model.methods().collect();
            let mut flow_ivars = class_state::instance_writes(methods.iter().copied(), app.pins_unresolved_params);
            for scope in model.scopes() {
                extract_ivar_assignments(&scope.body, &mut flow_ivars);
            }
            // The class object's own (`class_state`): what the class body's
            // `@x = …` sets, and its class methods.
            // A model's body is in run order.
            let statements = model.body.iter().filter_map(|item| match item {
                ModelBodyItem::Unknown { expr, .. } => Some((expr, crate::lower::model_to_library::touches_class_ivar(expr))),
                _ => None,
            });
            let constants = model.body.iter().filter_map(|item| match item {
                ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                    ExprNode::Assign { target: LValue::Const { path }, .. } => path.last(),
                    _ => None,
                },
                _ => None,
            });
            let owner = class_state::Owner { name: model.name.0.as_str(), constants: constants.collect() };
            let class_side = class_state::class_bindings(&owner, methods.iter().copied(), statements, superclasses.contains(model.name.0.as_str()), app.pins_unresolved_params);

            if !flow_ivars.is_empty() || !class_side.is_empty() {
                // Re-seed ctx with discovered ivars alongside @attributes.
                // Memoizing ivars become `Union<T, Nil>` to reflect that
                // the read can be nil before the first assignment.
                // The framework fills `@errors` for the reader it supplies, which a model's own does not use.
                // One that forwards to the inherited reader (`def errors; super; end`) answers the same state.
                let defines_own_errors = model.methods().any(|m| {
                    m.receiver == crate::dialect::MethodReceiver::Instance
                        && m.name.as_str() == "errors"
                        && !expr_calls_super(&m.body)
                });
                let mut reseeded = class_ivars;
                for (name, ty) in class_state::instance_bindings(flow_ivars, model.methods(), |_| false) {
                    // The app's own `@errors = nil` adds to what `errors` fills, and does not replace it.
                    let framework = reseeded.get(&name).filter(|_| tableless && !defines_own_errors && name.as_str() == "errors").cloned();
                    let ty = match framework {
                        Some(seed) => crate::analyze::body::union_of(seed, ty),
                        None => ty,
                    };
                    reseeded.insert(name, ty);
                }
                let reseeded_ctx = Ctx {
                    self_ty: Some(Ty::Class { id: model.name.clone(), args: vec![].into() }),
                    lexical_self: None,
                    ivar_bindings: reseeded,
                    local_bindings: HashMap::default(),
                    tuple_flow: Default::default(),
                    class_objects: Default::default(),
                    query_class_objects: Default::default(),
                    call_site_params: Default::default(),
                    unseen_params: Default::default(),
                    constants: class_constants.clone(),
                    annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
                };

                let mut class_side_ctx = reseeded_ctx.clone();
                class_side_ctx.ivar_bindings = class_side;
                for scope in model.scopes_mut() {
                    self.body_typer().analyze_expr(&mut scope.body, &reseeded_ctx);
                }
                for method in model.methods_mut() {
                    let side = if method.receiver == MethodReceiver::Class { &class_side_ctx } else { &reseeded_ctx };
                    let mctx = self.seed_method_params(side, &model_name, method, true);
                    self.body_typer().analyze_method_body(&mut method.body, &mctx);
                }
            }
            self.harvest_one_model(model, &app.schema);
        }
        drop(_typing_models);

        // ── Phase A: type Unknown body items + every action body
        // ── once per controller, with no parent inheritance.
        let _typing_controllers_a = crate::timings::begin("typing: controllers A");
        let controller_meta = parallel::map(&mut app.controllers, |controller| {
            let mut cache = None;
            // A controller the round did not move still has to produce
            // its metadata: Phase B resolves a dirty child's filters by
            // walking its ancestors' entries, and the view channel is
            // a union over every controller that feeds a template. So
            // only the `analyze_expr` calls are gated; the harvest below
            // reads the trees as the last pass that did walk them left
            // them, which is the same answer a retype would produce.
            let retype = dirty.is_none_or(|d| d.contains(&controller.name));
            // Phase 0: type the controller's `Unknown` body items so
            // in-class constants (`COMMENTS_PER_PAGE = 20`,
            // `TOTP_SESSION_TIMEOUT = (60 * 15)`, etc.) get
            // `value.ty` populated for the extract pass below. Same
            // rationale as the model loop.
            // Self is the controller's own class (registered in the class
            // registry with its parent link) so a bare sibling call like
            // `find_story` dispatches against this controller's methods and
            // walks the parent chain to the ApplicationController surface
            // (params/session/render). Previously self_ty was the *parent*,
            // which hid same-controller helpers from dispatch.
            let self_ty = Ty::Class {
                id: controller.name.clone(),
                args: vec![].into(),
            };
            let const_ctx = Ctx {
                self_ty: Some(self_ty.clone()),
                lexical_self: None,
                ivar_bindings: HashMap::default(),
                local_bindings: HashMap::default(),
                tuple_flow: Default::default(),
                class_objects: Default::default(),
                query_class_objects: Default::default(),
                call_site_params: Default::default(),
                unseen_params: Default::default(),
                constants: global_constants.clone(),
                annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
            };
            if retype {
                for item in controller.body.iter_mut() {
                    if let ControllerBodyItem::Unknown { expr, .. } = item {
                        self.body_typer().analyze_expr(expr, &const_ctx);
                    }
                }
            }
            // Own constants layered over the global registry — a same-named
            // constant declared on this controller shadows another class's.
            let class_constants =
                global_constants.with_own(extract_controller_const_assignments(&controller.body));

            let ctx = Ctx {
                self_ty: Some(self_ty.clone()),
                lexical_self: None,
                ivar_bindings: HashMap::default(),
                local_bindings: HashMap::default(),
                tuple_flow: Default::default(),
                class_objects: Default::default(),
                query_class_objects: Default::default(),
                call_site_params: Default::default(),
                unseen_params: Default::default(),
                constants: class_constants.clone(),
                annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
            };

            // Snapshot this controller's own segment of the filter chain
            // (not yet including parent's — that's Phase B), provenance-
            // tagged and concern-spliced in class-body order. All kinds
            // ride along for the persisted chain; the seeding paths below
            // read only Before/Around — `before_action` runs before the
            // action and `around_action` assigns its ivars before `yield`
            // (the canonical `@story = Story.find(..); yield` shape), so
            // both contribute ivars the action and its view see, while
            // `after_action` runs after rendering. Block-form filters'
            // bodies were already typed by the Phase 0 pass above.
            let (sourced_filters, block_filter_bindings) = build_sourced_filter_chain(
                controller,
                app.concern_spliced_actions.get(&controller.name),
            );

            // Pass A: analyze every action body once. Helper-method
            // params (`period(query)`) are seeded from the inferred-
            // params table so their bodies — and thus their harvested
            // return types — resolve; routed actions have empty param
            // rows and seed nothing.
            let ctrl_id = controller.name.clone();
            let spliced_from = app.concern_spliced_actions.get(&ctrl_id).cloned();
            if retype {
                for action in controller.actions_mut() {
                    // A concern method spliced into this controller carries
                    // its call-site observations under the MODULE's key
                    // (`fold_concern_param_sites`), whichever includer the
                    // sites were in.
                    let origin = spliced_from.as_ref().and_then(|m| m.get(&action.name));
                    let mut mctx = self.seed_action_params(
                        &ctx,
                        &ctrl_id,
                        origin,
                        &action.name,
                        &action.params,
                        &action.kw_params,
                        action.block_param.as_ref(),
                        action.rest_param.as_ref(),
                    );
                    self.analyze_action_defaults(action, &mut mctx, &ctrl_id, origin);
                    self.body_typer().analyze_method_body(&mut action.body, &mctx);
                }
            }

            // The class-side methods (`def self.x`, `class << self`),
            // typed with `self` the class itself. Nothing reads their
            // ivars into a view; typing them is what resolves their own
            // bodies and their harvested return types.
            if retype {
                for method in controller.body.iter_mut().filter_map(|item| match item {
                    ControllerBodyItem::ClassMethod { method, configuration_slot: None, .. } => {
                        Some(method)
                    }
                    _ => None,
                }) {
                    self.analyze_method_with_defaults(&ctx, &ctrl_id, method, false);
                }
            }

            // Own-action name keys only — ivar bindings are harvested
            // once below after `action_bodies` is complete (so
            // `instance_variable_set "@#{helper}"` can fold sibling
            // methods). Parent actions are layered in by Phase B.
            let mut action_bindings: HashMap<Symbol, HashMap<Symbol, Ty>> = controller
                .actions()
                .map(|a| (a.name.clone(), HashMap::default()))
                .collect();
            // Body-carrying twin of `action_bindings` — see the field
            // doc on `ControllerMeta::action_bodies`. Seeded
            // unconditionally (every own action/private helper, not
            // just the ones with a nonempty direct binding) because a
            // filter target like `authorize` writes nothing itself but
            // still needs to be a resolvable call target for
            // `collect_transitive_filter_ivars`.
            let mut action_bodies: HashMap<Symbol, Expr> =
                controller.actions().map(|a| (a.name.clone(), a.body.clone())).collect();

            // Register each block filter's synthetic target so the seeding
            // lookups (`merged_before_seed`, the view-ivar build) resolve it.
            for (target, ivars) in block_filter_bindings {
                action_bindings.insert(target, ivars);
            }
            // Same registration for `action_bodies`: a block-form
            // filter's target resolves through `sourced_filters`'
            // `Filter::block` (the full call expr the block-form filter
            // synthesized in `build_sourced_filter_chain`) rather than
            // through `block_filter_bindings` above, which only carries
            // the already-extracted direct ivars, not the body itself.
            // Re-deriving the block body here (instead of threading it
            // out of `build_sourced_filter_chain`'s return) keeps this
            // change out of that function, which a sibling branch also
            // edits.
            for (filter, _source) in &sourced_filters {
                let Some(call_expr) = &filter.block else { continue };
                let ExprNode::Send { block: Some(block), .. } = &*call_expr.node else {
                    continue;
                };
                let body: &Expr = match &*block.node {
                    ExprNode::Lambda { body, .. } => body,
                    _ => block,
                };
                action_bodies.entry(filter.target.clone()).or_insert_with(|| body.clone());
            }

            // Mixed-in concerns: Rails evaluates a module's `included do`
            // in the including class and defines the module's methods on
            // it. The `included do` filters were already spliced into
            // `sourced_filters` at their `include` site above; here we
            // type each module method body against *this* controller's
            // self (matching Rails: the body runs with the controller as
            // `self`) so its ivar assignments (`@account = …` in
            // AccountOwnedConcern#set_account) land in the bindings table
            // the filter seeding consults. Includes close transitively
            // (concerns include concerns); the controller's own
            // definitions win on a name clash.
            let mixed_in = controller_mixed_in_modules(controller, module_includes);
            if retype {
                for module_id in &mixed_in {
                    let Some(methods) = module_methods.get(module_id) else { continue };
                    for method in methods {
                        if action_bindings.contains_key(&method.name) {
                            continue;
                        }
                        // Reserve the name so a later concern cannot
                        // overwrite; bindings come from the harvest
                        // below once every body is registered.
                        action_bindings.entry(method.name.clone()).or_default();
                        let mut body = method.body.clone();
                        self.body_typer().analyze_expr(&mut body, &ctx);
                        // Unconditional: a concern method with no DIRECT
                        // write of its own (`authorize`) still needs its
                        // typed body as a resolution target for
                        // `collect_transitive_filter_ivars`.
                        action_bodies.entry(method.name.clone()).or_insert_with(|| body.clone());
                    }
                }
            } else if let Some((cached_bindings, cached_bodies)) =
                self.controller_action_meta_cache.get(&controller.name)
            {
                for module_id in &mixed_in {
                    let Some(methods) = module_methods.get(module_id) else { continue };
                    for method in methods {
                        if action_bindings.contains_key(&method.name) {
                            continue;
                        }
                        if let Some(ivars) = cached_bindings.get(&method.name) {
                            if !ivars.is_empty() {
                                action_bindings.insert(method.name.clone(), ivars.clone());
                            }
                        }
                        if let Some(body) = cached_bodies.get(&method.name) {
                            action_bodies
                                .entry(method.name.clone())
                                .or_insert_with(|| body.clone());
                        }
                    }
                }
            }

            // Harvest every method once `action_bodies` holds the full
            // includer table. `instance_variable_set "@#{helper}"` folds
            // against sibling methods (`instance_name`) and this
            // controller's class name.
            {
                let env = ivar_set::IvarNameEnv {
                    self_class: Some(&controller.name),
                    owned: Some(&action_bodies),
                    lookup: None,
                    models_by_ivar: Some(&models_by_ivar),
                    hash_readers: None,
                    untyped_keys: false,
                };
                for (name, body) in &action_bodies {
                    let mut ivars = HashMap::default();
                    extract_ivar_assignments_in(body, &mut ivars, &env);
                    action_bindings.insert(name.clone(), ivars);
                }
                if retype {
                    cache = Some((action_bindings.clone(), action_bodies.clone()));
                }
            }

            // Effect sets for the persisted chain are stamped once after
            // the typing fixpoint (`stamp_body_effects`); this snapshot
            // is empty here and patched from the converged trees.
            let action_effects: HashMap<Symbol, EffectSet> = HashMap::default();

            (
                controller.name.clone(),
                ControllerMeta {
                    self_ty,
                    sourced_filters,
                    action_bindings,
                    action_bodies,
                    action_effects,
                    class_constants,
                },
                cache,
            )
        });
        for (name, meta, cache) in controller_meta {
            if let Some((bindings, bodies)) = cache {
                let entry = action_meta_cache.entry(name.clone()).or_default();
                entry.0.extend(bindings);
                entry.1.extend(bodies);
            }
            meta_by_name.insert(name, meta);
        }
        drop(_typing_controllers_a);

        // Publish once per class after all reopenings have contributed.
        // A namespace-only part must not erase a sibling's memoized ivars.
        self.controller_action_meta_cache.extend(action_meta_cache);

        // Controller→layout-view ivar channel: every action that
        // renders also flows its ivars into whatever layout wraps it
        // (`controller_layout`, per action). Ivar reads in the layout
        // (e.g. `@current_user.name` in `layouts/application.html.erb`)
        // then type cleanly against the union of all contributing
        // actions' assignments. A method that is not an action feeds
        // every layout its class's actions render in.
        let (action_layouts, class_layouts) = {
            let layouts = crate::controller_layout::Layouts::new(&app.controllers, &app.views);
            let mut by_action: HashMap<(ClassId, Symbol), Vec<Symbol>> = HashMap::default();
            let mut by_class: HashMap<ClassId, Vec<Symbol>> = HashMap::default();
            for c in &app.controllers {
                let class = c.name.0.as_str();
                if by_class.contains_key(&c.name) {
                    continue;
                }
                by_class.insert(c.name.clone(), layouts.templates_of_class(class));
                let mut cursor = Some(c);
                let mut seen: BTreeSet<Symbol> = BTreeSet::new();
                for _ in 0..64 {
                    let Some(k) = cursor else { break };
                    for a in k.actions() {
                        if seen.insert(a.name.clone()) && layouts.is_action(class, a.name.as_str()) {
                            by_action.insert((c.name.clone(), a.name.clone()), layouts.templates_of_action(class, a.name.as_str()));
                        }
                    }
                    cursor = k.parent.as_ref().and_then(|p| app.controllers.iter().find(|o| o.name == *p));
                }
            }
            (by_action, by_class)
        };
        let layouts_for = |class: &ClassId, method: &Symbol| -> Vec<Symbol> {
            action_layouts
                .get(&(class.clone(), method.clone()))
                .or_else(|| class_layouts.get(class))
                .cloned()
                .unwrap_or_default()
        };
        let mut layout_ivars_by_view: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();
        // Per layout: the rendering actions that feed it, and how many of them assign each ivar.
        let mut layout_presence: HashMap<Symbol, (usize, HashMap<Symbol, usize>)> = HashMap::default();

        // Each controller's controller-wide ivar environment, kept so
        // the CONCERN MODULES it includes can be typed against it
        // further down. A concern's methods run on the includer and
        // read its ivars — `TrackedRoomVisit#remember_last_room_visited`
        // is `cookies.permanent[:last_room] = @room.id`, and `@room` is
        // RoomsController's `set_room` filter's. Phase A already types
        // a COPY of each concern method against the includer to harvest
        // its bindings, but the module's own body — the one `diagnose`
        // walks, and the one every emitted copy is cut from — was typed
        // with nothing.
        let mut controller_ivar_env: HashMap<ClassId, HashMap<Symbol, Ty>> = HashMap::default();
        // Each action's Phase B seed, which Phase B″ adds descendants' writes to.
        let mut action_seeds: HashMap<(ClassId, Symbol), HashMap<Symbol, Ty>> = HashMap::default();

        // Phase-B refinements, collected here and flushed into
        // `self.refined_action_bindings` after the loop — `self` is
        // borrowed immutably inside it.
        let mut refinements: Vec<((ClassId, Symbol), HashMap<Symbol, Ty>)> = Vec::new();

        // ── Phase B: walk each controller's parent chain to build
        // ── inherited (chained) filters + action bindings, then
        // ── re-analyze actions and harvest view ivars.
        //
        // Parent filters run BEFORE child filters (Rails semantics).
        // Action bindings are merged with NEAREST parent first so the
        // closest definition wins on name conflicts (mirrors Ruby
        // method-resolution order).
        let _typing_controllers_b = crate::timings::begin("typing: controllers B");
        let written_ivars = self.written_ivars.get_or_insert_with(|| app_written_ivars(app)).clone();
        enum Channel { Action, Layout, Partial }
        enum Event {
            View(Channel, Symbol, Vec<(Symbol, Ty)>),
            Presence(Symbol, Vec<Symbol>),
            Feeder(Symbol, ClassId),
            Resolution(ClassId, crate::app::ControllerResolution),
            IvarEnv(ClassId, HashMap<Symbol, Ty>),
            Seed((ClassId, Symbol), HashMap<Symbol, Ty>),
            Refinement((ClassId, Symbol), HashMap<Symbol, Ty>),
        }
        let outputs = parallel::map(&mut app.controllers, |controller| {
            let mut events = Vec::new();
            let ctrl_name = controller.name.clone();
            let Some(meta) = meta_by_name.get(&ctrl_name) else { return events };
            // Same gate as Phase A, for the same reason: the chained
            // tables, the resolution record and the view channel are
            // this pass's output whether or not the bodies moved.
            let retype = dirty.is_none_or(|d| d.contains(&ctrl_name));

            // Walk the parent chain to collect ancestor metadata,
            // using the pre-built `parent_link_by_name` map (built
            // before the analysis loops so it's available without
            // re-borrowing `app.controllers`). Walks all the way up
            // until hitting a class not registered as a Controller —
            // that's the boundary with framework-supplied parents
            // (e.g., `ActionController::Base`).
            //
            // Ingest stored each parent as Rubydex resolved it, so the
            // nested `module Admin; class AccountsController <
            // BaseController` already names `Admin::BaseController`.
            let mut ancestors: Vec<(ClassId, &ControllerMeta)> = Vec::new();
            let mut walk = controller.parent.clone();
            let mut visited: BTreeSet<ClassId> = BTreeSet::new();
            while let Some(parent_id) = walk {
                if !visited.insert(parent_id.clone()) {
                    // Defensive: cycles shouldn't exist in real Rails
                    // inheritance, but guard against pathological ingests.
                    break;
                }
                let Some(parent_meta) = meta_by_name.get(&parent_id) else { break };
                ancestors.push((parent_id.clone(), parent_meta));
                walk = parent_link_by_name.get(&parent_id).cloned().flatten();
            }

            // Build chained filters: ancestors first (oldest → newest),
            // then self. Rails: `before_action` callbacks fire in
            // registration order, with parent's running before child's.
            // Each entry carries (declaration, defined_in, included_via)
            // — the segment owner is the ancestor (or self) whose class
            // body put the filter in the chain.
            let mut chained_filters: Vec<(Filter, ClassId, ClassId)> = Vec::new();
            for (aid, ancestor) in ancestors.iter().rev() {
                chained_filters.extend(
                    ancestor
                        .sourced_filters
                        .iter()
                        .map(|(f, d)| (f.clone(), d.clone(), aid.clone())),
                );
            }
            chained_filters.extend(
                meta.sourced_filters
                    .iter()
                    .map(|(f, d)| (f.clone(), d.clone(), ctrl_name.clone())),
            );

            // Build chained action_bindings: nearest parent's
            // overlay last so closer-defined targets win.
            let mut chained_bindings: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();
            // Overlay each class's Phase-B refinements onto its Phase-A
            // harvest as we walk. Per-KEY, and only where the refined
            // value carries SHAPE — `is_unknown`, not `is_open`, because
            // `Untyped` is as empty an answer as `Var` and unioning it
            // into the controller-wide env widens every sibling binding
            // of the same name. Mastodon's `@account` came out
            // `Account | untyped` under the looser gate, which the IDE
            // smoke reads as a hover regression. This can add an answer,
            // never take one away.
            //
            // An override that calls `super` runs the overridden body
            // too, so its writes (`@message` in `MessagesController#create`
            // under `Messages::ByBotsController#create; super; ...`) stay
            // in the entry beside the override's own.
            let layer = |dst: &mut HashMap<Symbol, HashMap<Symbol, Ty>>,
                             owner: &ClassId,
                             name: &Symbol,
                             ivars: &HashMap<Symbol, Ty>,
                             calls_super: bool| {
                let mut merged = if calls_super {
                    dst.remove(name).unwrap_or_default()
                } else {
                    HashMap::default()
                };
                merged.extend(ivars.iter().map(|(k, v)| (k.clone(), v.clone())));
                if let Some(refined) =
                    self.refined_action_bindings.get(&(owner.clone(), name.clone()))
                {
                    for (k, v) in refined {
                        if is_clean_binding(v) {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                }
                dst.insert(name.clone(), merged);
            };
            let body_calls_super = |bodies: &HashMap<Symbol, Expr>, name: &Symbol| {
                bodies.get(name).is_some_and(expr_calls_super)
            };
            for (aid, ancestor) in ancestors.iter().rev() {
                for (name, ivars) in &ancestor.action_bindings {
                    let sup = body_calls_super(&ancestor.action_bodies, name);
                    layer(&mut chained_bindings, aid, name, ivars, sup);
                }
            }
            for (name, ivars) in &meta.action_bindings {
                let sup = body_calls_super(&meta.action_bodies, name);
                layer(&mut chained_bindings, &ctrl_name, name, ivars, sup);
            }

            // Body-carrying twin of `chained_bindings`, same flat
            // method-name → resolution table and the same
            // nearest-definition-wins ordering (ancestors oldest-first,
            // then self last). Unlike `chained_bindings` it carries no
            // Phase-B refinement layer — it exists only to give
            // `collect_transitive_filter_ivars` a body to resolve a
            // filter target's own receiverless calls into, immediately
            // below. Borrowed from `action_bodies` so we do not clone
            // every ancestor filter-target tree per controller per round.
            let mut chained_bodies: HashMap<Symbol, &Expr> = HashMap::default();
            let mut chained_owners: HashMap<Symbol, &ClassId> = HashMap::default();
            for (aid, ancestor) in ancestors.iter().rev() {
                for (name, body) in &ancestor.action_bodies {
                    chained_bodies.insert(name.clone(), body);
                    chained_owners.insert(name.clone(), aid);
                }
            }
            for (name, body) in &meta.action_bodies {
                chained_bodies.insert(name.clone(), body);
                chained_owners.insert(name.clone(), &ctrl_name);
            }

            // `self.class` in an inherited / mixed-in method is the
            // receiver class, so re-fold `instance_variable_set` names
            // against THIS controller. Parent harvest used the class
            // that wrote `include`, which is the wrong demodulize for
            // a subclass that only inherits the filter. Replace the
            // method's map (do not merge): a stale `@leaf_record` from
            // the parent's class name must not sit beside `@widget`.
            {
                let lookup = |n: &Symbol| chained_bodies.get(n).copied();
                let env = ivar_set::IvarNameEnv {
                    self_class: Some(&ctrl_name),
                    owned: None,
                    lookup: Some(&lookup),
                    models_by_ivar: Some(&models_by_ivar),
                    hash_readers: None,
                    untyped_keys: false,
                };
                for (name, body) in &chained_bodies {
                    let mut ivars = HashMap::default();
                    extract_ivar_assignments_in(body, &mut ivars, &env);
                    ivars.retain(|_, v| !v.is_open());
                    if ivars.is_empty() {
                        // A round that retypes the RHS open re-harvests nothing; skipping would leave the ancestor's `@leafable` where this class reads `@section`.
                        if let (Some(owner), Some(prev)) =
                            (chained_owners.get(name), chained_bindings.get_mut(name))
                        {
                            let from = ivar_set::IvarNameEnv { self_class: Some(*owner), ..env };
                            ivar_set::carry_reflected_sets(body, &from, &env, prev);
                        }
                        continue;
                    }
                    // An override calling `super` keeps the overridden
                    // body's writes layered above; only its own are
                    // re-folded here.
                    if expr_calls_super(body) {
                        chained_bindings.entry(name.clone()).or_default().extend(ivars);
                    } else {
                        chained_bindings.insert(name.clone(), ivars);
                    }
                }
            }

            // Transitive filter-target ivar writes: a Before/Around
            // filter target whose own body writes no ivar directly, but
            // reaches one through its own receiverless calls (Procore's
            // `authorize` → `set_variables_in_authorize!` →
            // `set_project_variables!` → `@project = ...`, three
            // methods away), gets that write folded into its
            // `chained_bindings` entry here. This runs once per
            // controller, before either seeding sweep below, so both
            // the per-action `merged_before_seed` overlay and the
            // controller-wide union just below read the augmented
            // entry for free — no other change needed to either.
            // See `collect_transitive_filter_ivars` for the depth cap
            // and may-write/nilability rules.
            for (filter, _, _) in &chained_filters {
                if !matches!(filter.kind, FilterKind::Before | FilterKind::Around) {
                    continue;
                }
                let Some(target_body) = chained_bodies.get(&filter.target) else { continue };
                let mut visited: BTreeSet<Symbol> = BTreeSet::new();
                visited.insert(filter.target.clone());
                let transitive = collect_transitive_filter_ivars(
                    target_body,
                    &chained_bodies,
                    MAX_FILTER_CALL_DEPTH,
                    &mut visited,
                    true,
                );
                if transitive.is_empty() {
                    continue;
                }
                let entry = chained_bindings.entry(filter.target.clone()).or_default();
                for (k, v) in transitive {
                    let merged = match entry.remove(&k) {
                        Some(prev) => crate::analyze::body::union_of(prev, v),
                        None => v,
                    };
                    entry.insert(k, merged);
                }
            }

            // Controller-wide ivar environment: in Ruby, instance
            // variables are shared mutable state across every method
            // invoked during a request, not per-method locals. A
            // `before_action :find_story` sets `@story`; a private
            // helper (`load_user_votes`) or a sibling action then
            // reads it without any syntactic assignment in its own
            // body. The per-action `merged_before_seed` only seeds
            // routed actions gated by `only:`/`except:`, so those
            // helper reads — and reads of assignments buried inside a
            // branch (`if (@message = ...)`) earlier in the same
            // method — bottom out as `ivar_unresolved`.
            //
            // Build a controller-wide union of every ivar assignment
            // (own + inherited, across all methods/filters) and seed
            // it as the BASE layer of every method. The per-action
            // `merged_before_seed` overlays on top (more precise for
            // the action's actual entry state), and the body-typer's
            // own flow refines further per-statement.
            //
            // The Nil arm is stripped from each base type: across a
            // method boundary the type system can't see the
            // find-then-guard idiom (`@x = M.find_by(..); redirect
            // unless @x`) that makes these ivars non-nil on the path
            // that reaches the reader, and keeping the Nil arm would
            // only trade an `ivar_unresolved` for a `send_dispatch`
            // on the (unreachable) nil case. `Var`/`Bottom` carry no
            // usable shape and are dropped.
            // Two seeding sweeps: a filter method's own binding may
            // depend on an ivar *another* filter seeds — Mastodon's
            // `set_status` reads the concern-seeded `@account` — and
            // Pass A harvested every binding before any seed existed,
            // leaving such dependent bindings `Var`. After the first
            // re-analysis retypes the bodies with the first-round seed,
            // re-harvest the bindings and seed once more. One extra
            // sweep resolves one filter→filter dependency hop; deeper
            // chains stay unresolved until a real fixpoint earns its
            // cost.
            for sweep in 0..2 {
                let controller_wide: HashMap<Symbol, Ty> = {
                    let mut env: HashMap<Symbol, Ty> = HashMap::default();
                    for ivars in chained_bindings.values() {
                        for (k, v) in ivars {
                            if v.is_open() {
                                continue;
                            }
                            let merged = match env.remove(k) {
                                Some(prev) => crate::analyze::body::union_of(prev, v.clone()),
                                None => v.clone(),
                            };
                            env.insert(k.clone(), merged);
                        }
                    }
                    let mut out: HashMap<Symbol, Ty> = env.into_iter()
                        .map(|(k, v)| (k, v.strip_nil()))
                        .collect();
                    // Not left unresolved: Ruby reads an ivar nothing in the app assigns as nil (lobsters' `@homeabout`).
                    if let Some(written) = &written_ivars {
                        let mut reads = BTreeSet::new();
                        for action in controller.actions() {
                            collect_ivar_reads(&action.body, &mut reads);
                        }
                        for name in reads {
                            // Not nil: `@_`-prefixed ivars are the framework's own state, which Rails sets outside the app.
                            if name.as_str().starts_with('_') || written.contains(&name) {
                                continue;
                            }
                            out.entry(name).or_insert(Ty::Nil);
                        }
                    }
                    events.push(Event::IvarEnv(ctrl_name.clone(), out.clone()));
                    out
                };

                // Pass B: re-analyze every method with the controller-wide
                // base seed plus any before_action-specific overlay. Every
                // method (routed action or private helper) is re-analyzed
                // so cross-method ivar reads resolve.
                if retype && (!controller_wide.is_empty() || !chained_filters.is_empty()) {
                    for action in controller.actions_mut() {
                        let mut seed = controller_wide.clone();
                        // Overlay the action's precise before_action seed:
                        // for an action that actually runs the filter, the
                        // filter's exact binding (including any Nil arm the
                        // action narrows itself) wins over the stripped base.
                        let has_open = |t: &Ty| match t {
                            Ty::Union { variants } => variants.iter().any(|arm| arm.is_open()),
                            other => other.is_open(),
                        };
                        for (k, v) in
                            merged_before_seed(&chained_filters, &action.name, &chained_bindings)
                        {
                            if v.is_open() || (has_open(&v) && seed.contains_key(&k)) {
                                continue;
                            }
                            seed.insert(k, v);
                        }
                        events.push(Event::Seed((ctrl_name.clone(), action.name.clone()), seed.clone()));
                        if seed.is_empty() {
                            continue;
                        }
                        let base_ctx = Ctx {
                            self_ty: Some(meta.self_ty.clone()),
                            lexical_self: None,
                            ivar_bindings: seed,
                            local_bindings: HashMap::default(),
                            tuple_flow: Default::default(),
                            class_objects: Default::default(),
                            query_class_objects: Default::default(),
                            call_site_params: Default::default(),
                            unseen_params: Default::default(),
                            constants: meta.class_constants.clone(),
                            annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
                        };
                        // Seed helper-method params from the inferred-params
                        // table too, so `period(query)`'s body resolves on
                        // the re-analysis pass (matches Pass A).
                        let origin = app
                            .concern_spliced_actions
                            .get(&ctrl_name)
                            .and_then(|m| m.get(&action.name));
                        let mut inner_ctx = self.seed_action_params(
                            &base_ctx,
                            &ctrl_name,
                            origin,
                            &action.name,
                            &action.params,
                            &action.kw_params,
                            action.block_param.as_ref(),
                            action.rest_param.as_ref(),
                        );
                        self.analyze_action_defaults(action, &mut inner_ctx, &ctrl_name, origin);
                        self.body_typer().analyze_method_body(&mut action.body, &inner_ctx);
                    }
                }

                if sweep == 1 {
                    break;
                }
                // Re-harvest bindings from the retyped bodies; only a
                // refinement (a previously Var/absent binding now
                // carrying shape) triggers the second sweep.
                let mut refined = false;
                let env = ivar_set::IvarNameEnv {
                    self_class: Some(&ctrl_name),
                    owned: None,
                    lookup: None,
                    models_by_ivar: Some(&models_by_ivar),
                    hash_readers: None,
                    untyped_keys: false,
                };
                for action in controller.actions() {
                    let mut ivars: HashMap<Symbol, Ty> = HashMap::default();
                    extract_ivar_assignments_in(&action.body, &mut ivars, &env);
                    for (k, v) in ivars {
                        if v.is_open() {
                            continue;
                        }
                        let entry = chained_bindings.entry(action.name.clone()).or_default();
                        let stale = entry
                            .get(&k)
                            .is_none_or(|t| t.is_open());
                        if stale {
                            entry.insert(k, v);
                            refined = true;
                        }
                    }
                }
                if !refined {
                    break;
                }
            }

            // Persist this controller's refinements so a SUBCLASS
            // analyzed later — this round or the next — inherits them.
            // `chained_bindings` also holds the ancestors' entries, so
            // only names this controller actually defines are recorded;
            // an inherited entry stays attributed to the class that
            // owns it.
            {
                let own: BTreeSet<Symbol> =
                    controller.actions().map(|a| a.name.clone()).collect();
                for (name, ivars) in &chained_bindings {
                    if !own.contains(name) {
                        continue;
                    }
                    let shaped: HashMap<Symbol, Ty> = ivars
                        .iter()
                        .filter(|(_, v)| is_clean_binding(v))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    if shaped.is_empty() {
                        continue;
                    }
                    events.push(Event::Refinement((ctrl_name.clone(), name.clone()), shaped));
                }
            }

            // Persist what this walk just resolved — the chained filter
            // list with provenance and the effective layout — instead of
            // discarding it: `ide::traceroute` and gap attribution
            // compose over `App::controller_resolutions` rather than
            // re-deriving the ancestor walk. `assigns`/`effects` resolve
            // each filter target against the chained tables (nearest
            // definition wins; bindings are post-sweep). Skip entries
            // name a filter to remove, not code that runs, so they carry
            // neither.
            {
                let mut chained_effects: HashMap<Symbol, EffectSet> = HashMap::default();
                for (_, ancestor) in ancestors.iter().rev() {
                    for (name, eff) in &ancestor.action_effects {
                        chained_effects.insert(name.clone(), eff.clone());
                    }
                }
                for (name, eff) in &meta.action_effects {
                    chained_effects.insert(name.clone(), eff.clone());
                }
                // Own methods were re-analyzed by the sweeps above —
                // prefer their refreshed effect sets over the Phase A
                // snapshot in `meta`.
                for action in controller.actions() {
                    chained_effects.insert(action.name.clone(), action.effects.clone());
                }
                let noise = |t: &Ty| t.is_open();
                let filter_chain: Vec<crate::app::ResolvedFilter> = chained_filters
                    .iter()
                    .map(|(filter, defined_in, included_via)| {
                        let runs = !filter.kind.is_skip();
                        let assigns: HashMap<Symbol, Ty> = if runs {
                            chained_bindings
                                .get(&filter.target)
                                .map(|ivars| {
                                    ivars
                                        .iter()
                                        .filter(|(_, v)| !noise(v))
                                        .map(|(k, v)| (k.clone(), v.clone()))
                                        .collect()
                                })
                                .unwrap_or_default()
                        } else {
                            HashMap::default()
                        };
                        let effects = if runs {
                            chained_effects.get(&filter.target).cloned().unwrap_or_default()
                        } else {
                            EffectSet::default()
                        };
                        crate::app::ResolvedFilter {
                            filter: filter.clone(),
                            defined_in: defined_in.clone(),
                            included_via: included_via.clone(),
                            assigns,
                            effects,
                        }
                    })
                    .collect();
                events.push(Event::Resolution(
                    ctrl_name.clone(),
                    crate::app::ControllerResolution {
                        filter_chain,
                        layouts: class_layouts.get(&ctrl_name).cloned().unwrap_or_default(),
                    },
                ));
            }

            // Build the per-view ivar map. Each view gets the action's
            // own assignments *plus* any before_action contribution
            // (which isn't syntactically present in the action body) —
            // both own and inherited filters apply. The same merged
            // ivar set is also folded into the effective layout's map
            // (union of names, union of types across all contributing
            // actions and controllers).
            let own_bodies: HashMap<Symbol, &Expr> = controller
                .actions()
                .map(|a| (a.name.clone(), &a.body))
                .collect();
            let fold_called_helper_ivars =
                |root_name: &Symbol,
                 root_body: &Expr,
                 root_owner: &ClassId,
                 ivars: &mut HashMap<Symbol, Ty>| {
                    const MAX_HELPER_CALL_DEPTH: usize = 8;
                    let mut visited: BTreeSet<Symbol> = BTreeSet::new();
                    visited.insert(root_name.clone());
                    let mut queue: std::collections::VecDeque<(&Expr, &ClassId, usize)> =
                        std::collections::VecDeque::new();
                    queue.push_back((root_body, root_owner, 0));
                    let callee = |method: &Symbol| -> Option<&Expr> {
                        own_bodies.get(method).copied().or_else(|| chained_bodies.get(method).copied())
                    };
                    // The helpers every run of the action reaches, through calls no branch, block or earlier `return` can skip.
                    let mut must: BTreeSet<Symbol> = BTreeSet::new();
                    // Breadth first: a helper is expanded at its shallowest depth, which a deeper path seen first would cap.
                    let mut must_queue: std::collections::VecDeque<(&Expr, usize)> = std::collections::VecDeque::from([(root_body, 0)]);
                    while let Some((body, depth)) = must_queue.pop_front() {
                        let mut calls: BTreeSet<Symbol> = BTreeSet::new();
                        must_self_calls(body, &mut calls);
                        for method in calls {
                            if method == *root_name || !must.insert(method.clone()) || depth + 1 >= MAX_HELPER_CALL_DEPTH {
                                continue;
                            }
                            if let Some(callee_body) = callee(&method) {
                                must_queue.push_back((callee_body, depth + 1));
                            }
                        }
                    }
                    let mut assigned_on_every_run: BTreeSet<Symbol> = BTreeSet::new();
                    let mut helper_ivars: HashMap<Symbol, Ty> = HashMap::default();
                    while let Some((body, owner, depth)) = queue.pop_front() {
                        let mut sites: Vec<SendSite> = Vec::new();
                        // Only own-class sites are consumed below, so helper
                        // attribution is irrelevant — an empty index keeps
                        // this walk self-contained.
                        self.collect_send_sites(
                            body,
                            Some(owner),
                            false,
                            &HashMap::default(),
                            &[],
                            None,
                            &mut sites,
                        );
                        for (class_id, method, _, _, _, _) in sites {
                            if class_id != *owner || !visited.insert(method.clone()) {
                                continue;
                            }
                            if let Some(hivars) = chained_bindings.get(&method) {
                                for (k, v) in hivars {
                                    if v.is_open() {
                                        continue;
                                    }
                                    if must.contains(&method) {
                                        assigned_on_every_run.insert(k.clone());
                                    }
                                    let merged = match helper_ivars.remove(k) {
                                        Some(prev) => crate::analyze::body::union_of(prev, v.clone()),
                                        None => v.clone(),
                                    };
                                    helper_ivars.insert(k.clone(), merged);
                                }
                            }
                            if depth + 1 < MAX_HELPER_CALL_DEPTH {
                                if let Some(callee_body) = own_bodies.get(&method).copied() {
                                    queue.push_back((callee_body, &ctrl_name, depth + 1));
                                } else if let (Some(callee_body), Some(callee_owner)) = (
                                    chained_bodies.get(&method).copied(),
                                    chained_owners.get(&method).copied(),
                                ) {
                                    queue.push_back((callee_body, callee_owner, depth + 1));
                                }
                            }
                        }
                    }
                    for (k, v) in helper_ivars {
                        let v = if assigned_on_every_run.contains(&k) {
                            v
                        } else {
                            crate::analyze::body::union_of(v, Ty::Nil)
                        };
                        ivars.entry(k).or_insert(v);
                    }
                };

            for action in controller.actions() {
                let mut ivars: HashMap<Symbol, Ty> = HashMap::default();
                let env = ivar_set::IvarNameEnv {
                    self_class: Some(&ctrl_name),
                    owned: None,
                    lookup: None,
                    models_by_ivar: Some(&models_by_ivar),
                    hash_readers: None,
                    untyped_keys: false,
                };
                extract_ivar_assignments_in(&action.body, &mut ivars, &env);
                bind_framework_assigned_ivars(&action.body, &mut ivars);
                for (k, v) in view_filter_seed(
                    &chained_filters,
                    &action.name,
                    &chained_bindings,
                    &chained_bodies,
                ) {
                    ivars.entry(k).or_insert(v);
                }
                // Ivars written by same-controller (or inherited) helper
                // methods this action calls — directly or transitively
                // (`show` → `render_listing` → `editor?` → `admin?` → `owner?`).
                // Ruby shares instance variables across the call chain, while
                // `before_action` paths were folded above. Cycle-safe BFS up
                // to `MAX_HELPER_CALL_DEPTH`; own and before_action assignments
                // already present win.
                fold_called_helper_ivars(&action.name, &action.body, &ctrl_name, &mut ivars);
                // An override calling `super` renders with what the
                // overridden action wrote too (its entry in
                // `chained_bindings` keeps both layers).
                if expr_calls_super(&action.body) {
                    if let Some(inherited) = chained_bindings.get(&action.name) {
                        for (k, v) in inherited {
                            if v.is_open() {
                                continue;
                            }
                            ivars.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                }
                self.action_names.bind_view(&mut ivars, &ctrl_name, &action.name, |name| self.controller_answer(&ctrl_name, name));
                for layout_name in layouts_for(&ctrl_name, &action.name) {
                    events.push(Event::Feeder(layout_name.clone(), ctrl_name.clone()));
                    if view_name_for_action(&ctrl_name, action).is_some() {
                        events.push(Event::Presence(layout_name.clone(), ivars.keys().cloned().collect()));
                    }
                    events.push(Event::View(Channel::Layout, layout_name,
                        ivars.iter().map(|(k, v)| (k.clone(), v.clone())).collect()));
                }
                // Content-partial seeding: when this action assigns a
                // string literal to a dynamic-render ivar
                // (`@above = 'for_domain'`) and a partial with the
                // resolved name exists, fold this action's ivars into
                // that partial's seed. Drives `@domain` / `@tag` /
                // `@categories` in the home content partials, which
                // `render partial: @above` only reaches at runtime.
                let prefix = controller_view_prefix(&ctrl_name);
                if !dynamic_render_ivars.is_empty() {
                    let mut literals = Vec::new();
                    collect_content_partial_literals(
                        &action.body,
                        &dynamic_render_ivars,
                        &mut literals,
                    );
                    for lit in literals {
                        let partial = content_partial_view_name(&lit, &prefix);
                        if !existing_view_names.contains(&partial) {
                            continue;
                        }
                        events.push(Event::View(Channel::Partial, partial,
                            ivars.iter().filter(|(_, v)| !v.is_open()).map(|(k, v)| (k.clone(), v.clone())).collect()));
                    }
                }
                // Action→view ivar channel. An action's ivars seed
                // every full template it renders: its primary
                // RenderTarget plus any `render :action`/`:template`/
                // `render_to_string :action` buried in a block. Union
                // (not overwrite) across all actions that feed a given
                // view — multiple actions render `:action => "index"`,
                // and the shared template reads the union of their
                // ivars, exactly like the layout-ivar union above.
                let mut view_targets: Vec<Symbol> = Vec::new();
                if let Some(view_name) = view_name_for_action(&ctrl_name, action) {
                    view_targets.push(view_name);
                }
                // The CONVENTIONAL template, whenever one exists. An
                // explicit `render` anywhere in the body — campfire's
                // `create` has one in a `rescue` — makes
                // `view_name_for_action` answer THAT template and only
                // that one, so the action's own
                // `messages/create.turbo_stream.erb` (the whole
                // message-post response) was fed by nothing. Rails
                // renders the conventional template on any path that
                // does not render or redirect, which is exactly the
                // path a rescue's render is the exception to. Gated on
                // the view EXISTING, so no phantom entry is minted for
                // a private helper or a redirect-only action.
                let conventional =
                    Symbol::from(format!("{prefix}/{}", action.name.as_str()).as_str());
                if existing_view_names.contains(&conventional) {
                    view_targets.push(conventional);
                }
                collect_action_render_views(&action.body, &prefix, &mut view_targets);
                let mut rendered_partials: Vec<String> = Vec::new();
                collect_action_render_partials(&action.body, true, &mut rendered_partials);
                let mut has_dynamic_render = render::has_dynamic_action_render(&action.body);
                // Helper-delegated renders: an action or helper that delegates
                // its `render :show` to a private helper (`github_failure` →
                // `render_listing` → `render :show`) still feeds the ivars it
                // assigns into that template. Walk same-controller and
                // inherited helper bodies via cycle-safe BFS (depth-bounded),
                // restricted to receiverless and explicit-`self` instance calls
                // so class-side calls (`self.class.audit`, `Ctrl.audit`) are
                // excluded and inherited helpers dispatching `self.helper`
                // resolve in the child controller's context.
                {
                    fn collect_self_instance_calls(
                        e: &Expr,
                        self_is_controller: bool,
                        out: &mut Vec<Symbol>,
                    ) {
                        if let ExprNode::Send { recv, method, args, block, .. } = &*e.node {
                            let on_self_instance = self_is_controller
                                && match recv {
                                    None => true,
                                    Some(r) => matches!(&*r.node, ExprNode::SelfRef),
                                };
                            if on_self_instance {
                                out.push(method.clone());
                            }
                            if let Some(r) = recv {
                                collect_self_instance_calls(r, self_is_controller, out);
                            }
                            for a in args {
                                collect_self_instance_calls(a, self_is_controller, out);
                            }
                            if let Some(b) = block {
                                let rebinds_self = matches!(
                                    method.as_str(),
                                    "instance_eval"
                                        | "instance_exec"
                                        | "class_eval"
                                        | "class_exec"
                                        | "module_eval"
                                        | "module_exec"
                                ) || (method.as_str() == "new"
                                    && recv.as_ref().is_some_and(|r| {
                                        matches!(
                                            &*r.node,
                                            ExprNode::Const { path }
                                                if path.last().is_some_and(|s| matches!(
                                                    s.as_str(),
                                                    "Class" | "Module" | "Struct"
                                                ))
                                        )
                                    }))
                                    || (method.as_str() == "define"
                                        && recv.as_ref().is_some_and(|r| {
                                            matches!(
                                                &*r.node,
                                                ExprNode::Const { path }
                                                    if path.last().is_some_and(|s| s.as_str() == "Data")
                                            )
                                        }));
                                let block_self_is_controller = if rebinds_self {
                                    on_self_instance
                                        && matches!(method.as_str(), "instance_eval" | "instance_exec")
                                } else {
                                    self_is_controller
                                };
                                collect_self_instance_calls(b, block_self_is_controller, out);
                            }
                            return;
                        }
                        e.node
                            .for_each_child(&mut |c| collect_self_instance_calls(c, self_is_controller, out));
                    }

                    const MAX_RENDER_HELPER_DEPTH: usize = 8;
                    let own_bodies: HashMap<Symbol, &Expr> = controller
                        .actions()
                        .map(|a| (a.name.clone(), &a.body))
                        .collect();
                    let mut visited: BTreeSet<Symbol> = BTreeSet::new();
                    visited.insert(action.name.clone());
                    let mut queue: std::collections::VecDeque<(&Expr, usize)> =
                        std::collections::VecDeque::new();
                    queue.push_back((&action.body, 0));
                    let mut helper_targets: Vec<Symbol> = Vec::new();
                    while let Some((body, depth)) = queue.pop_front() {
                        if depth >= MAX_RENDER_HELPER_DEPTH {
                            continue;
                        }
                        let mut calls: Vec<Symbol> = Vec::new();
                        collect_self_instance_calls(body, true, &mut calls);
                        for method in calls {
                            if !visited.insert(method.clone()) {
                                continue;
                            }
                            let own = own_bodies.get(&method).copied();
                            let next = own
                                .or_else(|| chained_bodies.get(&method).copied());
                            if let Some(callee_body) = next {
                                collect_action_render_views(callee_body, &prefix, &mut helper_targets);
                                collect_action_render_partials(callee_body, own.is_some(), &mut rendered_partials);
                                if render::has_dynamic_action_render(callee_body) {
                                    has_dynamic_render = true;
                                }
                                queue.push_back((callee_body, depth + 1));
                            }
                        }
                    }
                    for target in helper_targets {
                        let stem = format!("{}.", target.as_str());
                        if existing_view_names.contains(&target)
                            || existing_view_names.iter().any(|v| v.as_str().starts_with(&stem))
                        {
                            view_targets.push(target);
                        }
                    }
                    if has_dynamic_render {
                        let dir_prefix = format!("{prefix}/");
                        for view in existing_view_names {
                            if let Some(rest) = view.as_str().strip_prefix(&dir_prefix)
                                && !rest.contains('/')
                                && !rest.starts_with('_')
                            {
                                view_targets.push(view.clone());
                            }
                        }
                    }
                }
                // FORMAT VARIANTS of each target. Rails picks
                // `messages/create.turbo_stream.erb` over
                // `messages/create.html.erb` by the request's format,
                // and either one is the SAME action's template — but
                // the variant's view name carries the format suffix
                // (`messages/create.turbo_stream`) and so matched no
                // seed at all. campfire's whole message-post response
                // is that template, and both its reads of `@message`
                // reported `has no known type` about an ivar the action
                // two lines up assigns.
                for target in view_targets.clone() {
                    let stem = format!("{}.", target.as_str());
                    view_targets.extend(
                        existing_view_names
                            .iter()
                            .filter(|v| v.as_str().starts_with(&stem))
                            .cloned(),
                    );
                }
                // Not ahead of the format variants: the lowering renders the unsuffixed partial alone. A bare name is
                // looked up in the controller's directory, then each ancestor's, as in Rails.
                for name in rendered_partials {
                    view_targets.extend(
                        std::iter::once(prefix.clone())
                            .chain(ancestors.iter().map(|(id, _)| controller_view_prefix(id)))
                            .map(|dir| content_partial_view_name(&name, &dir))
                            .find(|partial| existing_view_names.contains(partial)),
                    );
                }
                view_targets.sort();
                view_targets.dedup();
                for view_name in view_targets {
                    events.push(Event::Feeder(view_name.clone(), ctrl_name.clone()));
                    events.push(Event::View(Channel::Action, view_name,
                        ivars.iter().map(|(k, v)| (k.clone(), v.clone())).collect()));
                }
            }

            // Inherited actions: a subclass that defines no `show` of
            // its own still renders `<child_prefix>/show` through the
            // parent-defined action — Admin::Settings::DiscoveryController
            // renders admin/settings/discovery/show from
            // Admin::SettingsController#show. The own-actions loop above
            // keys views by the defining controller only, so
            // ancestor-defined actions seeded nothing under the child's
            // prefix. Walk ancestors nearest-first (Ruby MRO); the
            // existing-view gate keeps private-helper bindings (which
            // share the bindings table) from minting phantom entries.
            {
                let own_names: BTreeSet<Symbol> =
                    controller.actions().map(|a| a.name.clone()).collect();
                let prefix = controller_view_prefix(&ctrl_name);
                let mut seen_inherited: BTreeSet<Symbol> = BTreeSet::new();
                for (ancestor_id, ancestor) in &ancestors {
                    for (name, binds) in &ancestor.action_bindings {
                        if own_names.contains(name) || !seen_inherited.insert(name.clone()) {
                            continue;
                        }
                        let view_name =
                            Symbol::from(format!("{prefix}/{}", name.as_str()).as_str());
                        if !existing_view_names.contains(&view_name) {
                            continue;
                        }
                        // The child's full filter chain applies when the
                        // inherited action runs in the child (same merge
                        // rule as the own-actions loop: action bindings
                        // win over filter contributions).
                        let mut ivars = binds.clone();
                        for (k, v) in view_filter_seed(
                            &chained_filters,
                            name,
                            &chained_bindings,
                            &chained_bodies,
                        ) {
                            ivars.entry(k).or_insert(v);
                        }
                        if let Some(body) = ancestor.action_bodies.get(name) {
                            fold_called_helper_ivars(name, body, ancestor_id, &mut ivars);
                        }
                        self.action_names.bind_view(&mut ivars, &ctrl_name, name, |name| self.controller_answer(&ctrl_name, name));
                        events.push(Event::Feeder(view_name.clone(), ctrl_name.clone()));
                        // Not left out of the layout: the inherited page renders through the child's layout as its own actions do.
                        for layout_name in layouts_for(&ctrl_name, name) {
                            events.push(Event::Presence(layout_name.clone(), ivars.keys().cloned().collect()));
                            events.push(Event::View(Channel::Layout, layout_name,
                                ivars.iter().map(|(k, v)| (k.clone(), v.clone())).collect()));
                        }
                        events.push(Event::View(Channel::Action, view_name,
                            ivars.iter().map(|(k, v)| (k.clone(), v.clone())).collect()));
                    }
                }
            }

            events
        });
        // Replay precisely the old joins, in input and per-controller order.
        for event in outputs.into_iter().flatten() {
            match event {
                Event::View(channel, view, values) => {
                    let partial = matches!(channel, Channel::Partial);
                    let table = match channel {
                        Channel::Action => &mut action_ivars_by_view,
                        Channel::Layout => &mut layout_ivars_by_view,
                        Channel::Partial => &mut content_partial_ivars,
                    };
                    let entry = table.entry(view).or_default();
                    for (k, v) in values {
                        let merged = match entry.remove(&k) {
                            Some(prev) if !partial && prev.is_unknown() => v,
                            Some(prev) if !partial && (v.is_unknown() || prev == v) => prev,
                            Some(prev) => body::union_of(prev, v),
                            None => v,
                        };
                        entry.insert(k, merged);
                    }
                }
                Event::Presence(layout, keys) => {
                    let (rendering, assigning) = layout_presence.entry(layout).or_default();
                    *rendering += 1;
                    for k in keys { *assigning.entry(k).or_default() += 1; }
                }
                Event::Feeder(view, owner) => { view_feeders.entry(view).or_default().insert(owner); }
                Event::Resolution(owner, value) => { controller_resolutions.insert(owner, value); }
                Event::IvarEnv(owner, value) => { controller_ivar_env.insert(owner, value); }
                Event::Seed(key, value) => { action_seeds.insert(key, value); }
                Event::Refinement(key, value) => { refinements.push((key, value)); }
            }
        }
        drop(_typing_controllers_b);
        // Flush Phase B's refinements. Later rounds of the whole-program
        // fixpoint read them back through `layer` above, which is what
        // carries a parent's refined binding down to a subclass.
        for (key, ivars) in refinements {
            let entry = self.refined_action_bindings.entry(key).or_default();
            for (k, v) in ivars {
                entry.insert(k, v);
            }
        }

        // The union of every includer's ivar environment, per concern.
        // Derived here because `controller_ivar_env` is only complete
        // now, and derived ONCE because both readers below — Phase B′
        // and the library-class loop — want the same answer and neither
        // writes `controller_ivar_env` again.
        let concern_ivar_env = concern_ivar_env_of(app, &controller_ivar_env, module_includes);

        // ── Phase B′: re-type the concern methods spliced into each
        // ── includer, against the CONCERN's ivar environment.
        //
        // `splice_concerns_into_controllers` copies a concern's methods
        // into the class that includes it, and Phase B above typed each
        // copy against THAT class's environment. For a concern included
        // high in the chain that is the wrong environment: campfire puts
        // `include TrackedRoomVisit` on ApplicationController, and its
        // `remember_last_room_visited` reads `@room` — which
        // ApplicationController never sets, because the method runs as a
        // before_action on the Rooms controllers BELOW it. The copy typed
        // `@room` as nothing and `diagnose` reported it at the concern's
        // own source line, which reads as a compiler bug rather than the
        // seeding gap it is.
        //
        // The honest seed is the union across includers — exactly what
        // `concern_ivar_env_of` computes, and it is available only HERE:
        // it is derived from `controller_ivar_env`, which the Phase B loop
        // is still filling until the line above. So this is a separate
        // pass rather than an overlay inside Phase B, and it is additive:
        // the controller's own binding still wins wherever it has one, and
        // only names the includer lacks are filled from the concern.
        if !app.concern_spliced_actions.is_empty() {
            let _typing_concerns = crate::timings::begin("typing: concern splice");
            let origins = &app.concern_spliced_actions;
            let mut predicates_by_name: HashMap<&Symbol, Vec<&Expr>> = HashMap::default();
            for ((_, name), (_, body)) in &self.predicate_bodies {
                predicates_by_name.entry(name).or_default().push(body);
            }
            // Each controller's actions type against the registry alone, so the controllers are typed side by side.
            parallel::map(&mut app.controllers, |controller| {
                let Some(by_method) = origins.get(&controller.name) else { return };
                if dirty.is_some_and(|d| !d.contains(&controller.name)) {
                    return;
                }
                let empty_env = HashMap::default();
                let own_env = controller_ivar_env.get(&controller.name).unwrap_or(&empty_env);
                let self_ty = Ty::Class { id: controller.name.clone(), args: vec![].into() };
                let ctrl_name = controller.name.clone();
                // First pass (read-only): find only the concern-spliced actions
                // that actually receive a pseudo-key or a newly-filled plain
                // ivar that the action's body or defaults touch. Controllers
                // where no action qualifies skip building `class_constants`
                // and cloning environments altogether.
                let mut pending: Vec<(usize, &ClassId, Vec<(&Symbol, &Ty)>)> = Vec::new();
                for (idx, action) in controller.actions().enumerate() {
                    let Some(module) = by_method.get(&action.name) else { continue };
                    let Some(from_concern) = concern_ivar_env.get(module) else { continue };
                    let mut newly_filled: Vec<(&Symbol, &Ty)> = Vec::new();
                    let mut has_pseudo_key = false;
                    for (k, v) in from_concern {
                        // The includer's own answer wins; the concern only
                        // fills what that environment has nothing to say
                        // about. An `is_open` arm is nothing to say.
                        if own_env.get(k).is_none_or(|t| t.is_open()) {
                            if action_names::is_pseudo_key(k) {
                                has_pseudo_key = true;
                            }
                            newly_filled.push((k, v));
                        }
                    }
                    if newly_filled.is_empty() {
                        continue;
                    }
                    if has_pseudo_key
                        || action_touches_any_ivar(action, &newly_filled, &predicates_by_name)
                    {
                        pending.push((idx, module, newly_filled));
                    }
                }
                if pending.is_empty() {
                    return;
                }
                // The same constants Phase B typed this controller's
                // bodies with. Passing an empty map here would make the
                // re-type LOSE a constant binding Phase B had already
                // established — this pass must only ever add.
                let class_constants =
                    global_constants.with_own(extract_controller_const_assignments(&controller.body));
                let mut cursor = 0usize;
                for (idx, action) in controller.actions_mut().enumerate() {
                    if cursor >= pending.len() {
                        break;
                    }
                    if pending[cursor].0 != idx {
                        continue;
                    }
                    let (_, module, ref newly_filled) = pending[cursor];
                    cursor += 1;
                    let mut seed = own_env.clone();
                    for &(k, v) in newly_filled {
                        seed.insert(k.clone(), v.clone());
                    }
                    let base_ctx = Ctx {
                        self_ty: Some(self_ty.clone()),
                        lexical_self: None,
                        ivar_bindings: seed,
                        local_bindings: HashMap::default(),
                        tuple_flow: Default::default(),
                        class_objects: Default::default(),
                        query_class_objects: Default::default(),
                        call_site_params: Default::default(),
                        unseen_params: Default::default(),
                        constants: class_constants.clone(),
                        annotate_self_dispatch: false,
                        in_view: false, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
                        view_name: None,
                    };
                    let origin = Some(module);
                    let mut inner_ctx = self.seed_action_params(
                        &base_ctx,
                        &ctrl_name,
                        origin,
                        &action.name,
                        &action.params,
                        &action.kw_params,
                        action.block_param.as_ref(),
                        action.rest_param.as_ref(),
                    );
                    self.analyze_action_defaults(action, &mut inner_ctx, &ctrl_name, origin);
                    self.body_typer().analyze_method_body(&mut action.body, &inner_ctx);
                }
            });
        }
        // ── Phase B″: re-type an ancestor's own methods against what its
        // ── descendants write.
        //
        // A method on ApplicationController runs on every controller below
        // it, so an ivar only a subclass's action writes (lobsters'
        // `@requested_path`, read by an exception-notifier hook) is that
        // subclass's type there, and nil wherever no action wrote it.
        // Additive as Phase B′ is: the ancestor's own binding wins.
        {
            let descendant_env = descendant_ivar_env_of(app, &controller_ivar_env);
            parallel::map(&mut app.controllers, |controller| {
                let Some(from_below) = descendant_env.get(&controller.name) else { return };
                if dirty.is_some_and(|d| !d.contains(&controller.name)) {
                    return;
                }
                let own_env = controller_ivar_env.get(&controller.name).cloned().unwrap_or_default();
                let self_ty = Ty::Class { id: controller.name.clone(), args: vec![].into() };
                let ctrl_name = controller.name.clone();
                let class_constants =
                    global_constants.with_own(extract_controller_const_assignments(&controller.body));
                let spliced = app.concern_spliced_actions.get(&ctrl_name).cloned().unwrap_or_default();
                for action in controller.actions_mut() {
                    // Not a concern's copy: Phase B′ seeded that from the concern's includers
                    if spliced.contains_key(&action.name) {
                        continue;
                    }
                    // Not the controller-wide seed alone: the action's own before_action overlay (a filter's Nil arm) stays.
                    let mut seed = action_seeds
                        .get(&(ctrl_name.clone(), action.name.clone()))
                        .cloned()
                        .unwrap_or_else(|| own_env.clone());
                    let mut filled = false;
                    for (k, v) in from_below {
                        if seed.get(k).is_none_or(|t| t.is_open()) {
                            seed.insert(k.clone(), crate::analyze::body::union_of(v.clone(), Ty::Nil));
                            filled = true;
                        }
                    }
                    if !filled {
                        continue;
                    }
                    let base_ctx = Ctx {
                        self_ty: Some(self_ty.clone()),
                        lexical_self: None,
                        ivar_bindings: seed,
                        local_bindings: HashMap::default(),
                        tuple_flow: Default::default(),
                        class_objects: Default::default(),
                        query_class_objects: Default::default(),
                        call_site_params: Default::default(),
                        unseen_params: Default::default(),
                        constants: class_constants.clone(),
                        annotate_self_dispatch: false,
                        in_view: false, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: false,
                        view_name: None,
                    };
                    let mut inner_ctx = self.seed_action_params(
                        &base_ctx,
                        &ctrl_name,
                        None,
                        &action.name,
                        &action.params,
                        &action.kw_params,
                        action.block_param.as_ref(),
                        action.rest_param.as_ref(),
                    );
                    self.analyze_action_defaults(action, &mut inner_ctx, &ctrl_name, None);
                    self.body_typer().analyze_method_body(&mut action.body, &inner_ctx);
                }
            });
        }
        // Library classes (non-model classes under app/models/): mirror
        // the per-model body typing pass on a smaller surface — no
        // schema attributes, no associations, just methods. Two-pass
        // ivar discovery handles `def initialize(x); @x = x; end`
        // shapes where reads in subsequent methods (`@x.foo`) resolve
        // against the type written in initialize.
        // Mailer→view ivar channel: a mailer action's `@resource = …`
        // bindings seed its template the same way a controller action's
        // do (`UserMailer#welcome` renders `user_mailer/welcome.html.*`
        // — Rails' implicit template lookup, no render call in source).
        // Identify mailers by parent chain up front; the harvest itself
        // rides the library-class typing loop below, after each method
        // body has been typed once.
        let superclasses = class_state::superclasses(app);
        let mailer_names: crate::det::HashSet<ClassId> = {
            let parent_of: HashMap<&ClassId, Option<&ClassId>> = app
                .library_classes
                .iter()
                .map(|lc| (&lc.name, lc.parent.as_ref()))
                .collect();
            app.library_classes
                .iter()
                .filter(|lc| {
                    let mut cur = Some(&lc.name);
                    let mut depth = 0usize;
                    while let Some(id) = cur {
                        // `Devise::Mailer` is itself an ActionMailer
                        // subclass living in the gem — app mailers that
                        // extend it (Mastodon's UserMailer) dead-end
                        // there, so accept it as a terminal too.
                        if matches!(id.0.as_str(), "ActionMailer::Base" | "Devise::Mailer") {
                            return true;
                        }
                        depth += 1;
                        if depth > 32 {
                            break;
                        }
                        cur = parent_of.get(id).copied().flatten();
                    }
                    false
                })
                .map(|lc| lc.name.clone())
                .collect()
        };

        // A `CurrentAttributes` ivar is written from OUTSIDE the class,
        // through the class-level forwarder `ingest::current_attributes`
        // synthesizes (`Current.session = session`). The syntactic
        // harvest below reads the class's OWN methods, where the only
        // write it can see is the generated `def session=(value); @session
        // = value; end` — a parameter with no type. So the whole class
        // was shapeless, and campfire routes essentially every
        // per-request read through it: `Current.user.rooms`, and every
        // ivar downstream of one, landed unresolved.
        //
        // Survey the app for those writes and let their VALUE types be
        // the seed. This is evidence, not convention: the type is
        // whatever the app actually assigns.
        //
        // The survey is a whole-app walk, so it is scoped to the
        // classes the loop below will actually read it for. Narrowed
        // dirty sets already include every `current_attribute_classes`
        // entry (see `dirty_retype`); mailers stay surveyed either way
        // because their ivar harvest feeds views.
        // Both surveys below read every body, and a body no pass has
        // rewritten since the last survey gives what it gave then. Those
        // are this pass's frontier, which models and controllers above
        // have already retyped, and the classes earlier passes retyped
        // after the last survey.
        let library_setup = crate::timings::begin("typing: library setup");
        let stale: Option<crate::det::HashSet<ClassId>> = match (self.retyped_since_survey.take(), dirty) {
            (Some(mut pending), Some(d)) => {
                pending.extend(d.iter().cloned());
                Some(pending)
            }
            _ => None,
        };
        let current_attribute_writes: HashMap<ClassId, HashMap<Symbol, Ty>> = {
            let targets: crate::det::HashSet<&ClassId> = app
                .current_attribute_classes
                .iter()
                .filter(|id| {
                    dirty.is_none_or(|d| d.contains(id)) || mailer_names.contains(id)
                })
                .collect();
            let mut out: HashMap<ClassId, HashMap<Symbol, Ty>> = HashMap::default();
            // Kept current whether or not this pass reads it, so a later
            // pass can trust what it reuses.
            let all: crate::det::HashSet<&ClassId> = app.current_attribute_classes.iter().collect();
            let custom_set: crate::det::HashSet<&ClassId> = app
                .library_classes
                .iter()
                .filter(|lc| {
                    all.contains(&lc.name)
                        && lc.methods().any(|m| {
                            m.receiver == MethodReceiver::Class
                                && m.name.as_str() == "set"
                                && !m.name_span.is_synthetic()
                        })
                })
                .map(|lc| &lc.name)
                .collect();
            if !all.is_empty() {
                self.surveys.attr_writes(app, &all, &custom_set, stale.as_ref());
            }
            if !targets.is_empty() {
                let mut views = Vec::new();
                for view in &app.views {
                    collect_const_attr_writes(&view.body, &all, &custom_set, &mut views);
                }
                for (target, name, ty) in self.surveys.attr_writes.iter().flatten().chain(&views) {
                    if !targets.contains(target) {
                        continue;
                    }
                    let entry = out.entry(target.clone()).or_default();
                    let merged = match entry.remove(name) {
                        Some(prev) if prev == *ty => prev,
                        Some(prev) => crate::analyze::body::union_of(prev, ty.clone()),
                        None => ty.clone(),
                    };
                    entry.insert(name.clone(), merged);
                }
            }
            out
        };

        // A concern's methods RUN ON THE INCLUDER. Typed against the
        // module's own registry, `sessions.pluck(:ip_address)` in
        // `User::Bannable` had no `sessions` to resolve — the module
        // declares no association — and every send in the body came
        // out untyped: the `compact_blank` behind it was never
        // grounded, and on spinel the whole chain was `undefined method
        // 'each' for unknown` (campfire's ban flow, 5 tests). When
        // exactly one class includes the module (transitively — a
        // concern that includes a concern is still one includer's), its
        // bodies are typed with THAT class as `self`, which is the
        // class Ruby gives them. Several includers keep the module's
        // own view: a body typed against one includer would be wrong
        // for the others, and a union `self` is a poly cliff on every
        // send.
        let sole_includer = app.sole_includer_of_modules();

        // Parameterized mailers: `ProductMailer.with(product: self,
        // subscriber: subscriber).in_stock` makes `params[:product]` a
        // Product inside the mailer and its templates — the `.with`
        // hash IS the mailer's params, not the request's. Harvest every
        // call site's kwargs (typed by the pass that walked the caller;
        // the fixpoint re-runs this with refined types) into one row
        // per mailer, union per key across sites.
        self.surveys.mailer_withs(app, &mailer_names, stale.as_ref());
        let mailer_with_params = self.surveys.mailer_with_params();
        // `.with` rows advance from (possibly retyped) callers without
        // marking the mailer dirty via the caller-closure. Force body
        // retype when the params row moved so `@x = params[:x]` ivars
        // in ViewSeeds stay aligned with template `params`.
        let params_sym = Symbol::from("params");
        let mailers_needing_retype: crate::det::HashSet<ClassId> = mailer_names
            .iter()
            .filter_map(|m| {
                let row = mailer_with_params.get(m)?;
                let new_ty = Ty::Record { row: row.clone() };
                let old = self
                    .classes
                    .get(m)
                    .and_then(|c| c.instance_methods.get(&params_sym));
                if old == Some(&new_ty) {
                    None
                } else {
                    Some(m.clone())
                }
            })
            .collect();
        // What this pass retypes after the surveys, for the next one.
        self.retyped_since_survey = dirty.map(|d| d.iter().chain(&mailers_needing_retype).cloned().collect());
        // The frontier omits these mailers, and the next unification must
        // not reuse the sites they had before this retype.
        if let Some(retyped) = self.retyped_since_unify.as_mut() {
            retyped.extend(mailers_needing_retype.iter().cloned());
        }
        let mut mailer_params_by_view: HashMap<Symbol, Ty> = HashMap::default();
        // A mailer whose `mail` looks its template up renders one named after its action under another directory too
        // (Devise's scoped `users/mailer/confirmation_instructions`).
        // Both read every library class's trees, so they are read from the kept
        // per-class reads, refreshed for the classes `stale` names (the surveys' rule).
        self.surveys.library_reads(app, stale.as_ref());
        let looking = crate::lower::mailer_templates::looking_up_mailers_with(app, &self.surveys.template_opts(app));
        let looking_up = crate::lower::mailer_templates::lookup_dirs_of(app, looking);

        // A mailer's modules write its ivars too: Devise's `devise_mail` sets `@resource` and `@email` from
        // `Devise::Mailers::Helpers`, which its templates read. As last typed: the fixpoint reruns this.
        // A module's reopenings are one module: each declaration adds its writes and includes.
        let module_ivars = self.surveys.module_ivars(app);
        drop(library_setup);
        let _typing_library = crate::timings::begin("typing: library");
        // Preserve each mailer's registry write before its original position.
        let mut start = 0;
        while start < app.library_classes.len() {
            if let Some(row) = mailer_with_params.get(&app.library_classes[start].name) {
                self.classes.entry(app.library_classes[start].name.clone()).or_default()
                    .instance_methods.insert(params_sym.clone(), Ty::Record { row: row.clone() });
            }
            let end = (start + 1..app.library_classes.len())
                .find(|&i| mailer_with_params.contains_key(&app.library_classes[i].name))
                .unwrap_or(app.library_classes.len());
            let outputs = parallel::map(&mut app.library_classes[start..end], |lc| {
            let mut views = Vec::new();
            // Same gate as the controller loops, with one thing it still
            // owes the views half: a MAILER's ivar harvest seeds its
            // template, so the `flow_ivars` walk below runs for one even
            // when its bodies are left alone.
            let lc_name = lc.name.clone();
            let retype = dirty.is_none_or(|d| d.contains(&lc_name))
                || mailers_needing_retype.contains(&lc_name);
            if !retype && !mailer_names.contains(&lc_name) {
                return views;
            }
            let self_id = if lc.is_module {
                sole_includer.get(&lc.name).cloned().unwrap_or_else(|| lc.name.clone())
            } else {
                lc.name.clone()
            };
            let class_ctx = Ctx {
                self_ty: Some(Ty::Class { id: self_id, args: vec![].into() }),
                lexical_self: None,
                ivar_bindings: HashMap::default(),
                local_bindings: HashMap::default(),
                tuple_flow: Default::default(),
                class_objects: Default::default(),
                query_class_objects: Default::default(),
                call_site_params: Default::default(),
                unseen_params: Default::default(),
                // Not empty: a constant the class macros made (an option's default lambda) has no source answer, and the
                // bare-name values are where its reads find it.
                constants: global_constants.clone(), annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: self.helper_modules.contains(&lc.name),
            };

            if retype {
                // Class side: an initializer runs in the class body, where `self` is the class (`class_attribute
                // :x, default: field_helpers` calls `FormBuilder.field_helpers`), and an unknown method there raises
                // when the class loads.
                // Not the sole includer a module's methods are typed against: its own body is the module's.
                let body_ctx = Ctx {
                    class_side: true,
                    self_ty: Some(Ty::Class { id: lc.name.clone(), args: vec![].into() }),
                    ..class_ctx.clone()
                };
                for initializer in lc.ran.variables_mut() {
                    self.body_typer().analyze_expr(initializer, &body_ctx);
                }
                for (_, value) in lc.constants_mut() {
                    if self.data_factories.contains_key(&value.span) || self.class_factories.contains_key(&value.span) {
                        self.body_typer().analyze_expr(value, &class_ctx);
                    }
                }
                for method in lc.methods_mut() {
                    // A default is an expression of the class body too, and
                    // its type is half of what an optional parameter IS:
                    // `for_user = Current.user` is a User whenever the
                    // caller leaves it out. Typed here so `seed_method_params`
                    // and the stamped signature can fold it in. Use the
                    // seeded method ctx so claimed-macro templates
                    // (`has_markdown(name, strict_loading:
                    // strict_loading_by_default)`) do not ledger
                    // ActiveRecord::Base noise on the default expression.
                    let mctx = self.seed_method_params(&class_ctx, &lc_name, method, true);
                    for p in &mut method.params {
                        if let Some(default) = &mut p.default {
                            self.body_typer().analyze_expr(default, &mctx);
                        }
                    }
                    self.body_typer().analyze_method_body(&mut method.body, &mctx);
                }
            }

            // Each side's variables (`class_state`): an instance's, as its
            // methods write them, and the class object's.
            let mut flow_ivars = class_state::instance_writes(lc.methods(), app.pins_unresolved_params);
            let owner = class_state::Owner { name: lc_name.0.as_str(), constants: lc.constants().map(|(name, _)| name).collect() };
            let class_side_flow = class_state::class_bindings(&owner, lc.methods(), lc.ran.expressions(), superclasses.contains(lc_name.0.as_str()), app.pins_unresolved_params);
            // A statement of the body reads what the ones above it wrote (`@h = {}`, then `@h[:a] = 1`).
            if retype && lc.ran.has_variables() {
                let constants: Vec<Symbol> = lc.constants().map(|(name, _)| name.clone()).collect();
                let owner_of_body = class_state::Owner { name: lc_name.0.as_str(), constants: constants.iter().collect() };
                let body_ctx = Ctx {
                    class_side: true,
                    self_ty: Some(Ty::Class { id: lc.name.clone(), args: vec![].into() }),
                    ..class_ctx.clone()
                };
                // Only what ran by then: a read above the first write is not of the written type.
                let methods: Vec<MethodDef> = lc.methods().cloned().collect();
                let mut ran: Vec<Expr> = Vec::new();
                for initializer in lc.ran.variables_mut() {
                    let above = ran.iter().map(|e| (e, true));
                    let ivar_bindings = class_state::class_bindings(&owner_of_body, &methods, above, superclasses.contains(lc_name.0.as_str()), app.pins_unresolved_params);
                    self.body_typer().analyze_expr(initializer, &Ctx { ivar_bindings, ..body_ctx.clone() });
                    ran.push(initializer.clone());
                }
            }
            if mailer_names.contains(&lc_name) {
                let mut pending: Vec<ClassId> = lc.cloned_includes();
                let mut seen: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
                while let Some(m) = pending.pop() {
                    if !seen.insert(m.clone()) {
                        continue;
                    }
                    for (name, (found, includes)) in module_ivars.iter().filter(|(n, _)| **n == m || n.0.as_str().ends_with(&format!("::{}", m.0.as_str()))) {
                        let _ = name;
                        // Every included module's write is a value the ivar can hold.
                        for (k, v) in found {
                            let joined = match flow_ivars.get(k) {
                                Some(have) => crate::analyze::body::union_of(have.clone(), v.clone()),
                                None => v.clone(),
                            };
                            flow_ivars.insert(k.clone(), joined);
                        }
                        pending.extend(includes.iter().cloned());
                    }
                }
            }
            // A CONTROLLER CONCERN's ivars are the includer's. Its
            // methods run on the controller and read what the
            // controller's filters set, so the module's own body is
            // typed against the union of every includer's environment.
            // Its own assignments win — those are the concern's answer
            // about itself.
            if let Some(env) = concern_ivar_env.get(&lc_name) {
                for (k, v) in env {
                    flow_ivars.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            // The write sites win over the syntactic harvest: for a
            // CurrentAttributes attribute the harvest sees only the
            // generated writer's untyped parameter, which is the
            // absence of an answer, not a competing one.
            let is_current_attributes = current_attribute_writes.contains_key(&lc_name);
            if let Some(writes) = current_attribute_writes.get(&lc_name) {
                for (name, ty) in writes {
                    // The Nil arm is ADDED, unlike the controller-wide
                    // ivar seed's `strip_nil`: a CurrentAttributes
                    // attribute is nil until the request's setup writes
                    // it and is reset after, so nil is the attribute's
                    // own state, not evidence the write sites carry.
                    // They used to carry it by accident — `Current.session
                    // = session` under `if session = find_session_by_cookie`
                    // read `Session?` until the narrowing (fbd7f350) made
                    // it `Session` — and the day it left, `def signed_in?;
                    // Current.user.present?; end` folded to `true` against
                    // the non-nilable type: a correct fold of an incorrect
                    // type, campfire signed everyone in and the join-code
                    // page stopped 404ing (users_controller 6 -> 2). A lie
                    // the type system can act on is worse than a gap.
                    flow_ivars.insert(
                        name.clone(),
                        crate::analyze::body::union_of(ty.clone(), Ty::Nil),
                    );
                }
            }

            if mailer_names.contains(&lc_name) {
                let prefix = lc_name
                    .0
                    .as_str()
                    .split("::")
                    .map(crate::naming::snake_case)
                    .collect::<Vec<_>>()
                    .join("/");
                for method in lc.methods() {
                    if method.receiver != crate::dialect::MethodReceiver::Instance
                        || method.kind != crate::dialect::AccessorKind::Method
                        || method.name.as_str() == "initialize"
                    {
                        continue;
                    }
                    let mut ivars: HashMap<Symbol, Ty> = HashMap::default();
                    extract_ivar_assignments(&method.body, &mut ivars);
                    // Back-fill from the class-wide flow set, nil-widened:
                    // mailers set shared ivars in `before_action` filters
                    // (`set_instance` → `@instance`), which the ingest
                    // doesn't attribute per-action. The action's own
                    // precise bindings win; class-wide ones arrive as
                    // `T | Nil` since we can't prove the filter ran.
                    for (name, ty) in &flow_ivars {
                        ivars.entry(name.clone()).or_insert_with(|| {
                            crate::analyze::body::union_of(ty.clone(), Ty::Nil)
                        });
                    }
                    let view_name = Symbol::from(format!("{prefix}/{}", method.name.as_str()).as_str());
                    let params = mailer_with_params.get(&lc_name).map(|row| Ty::Record { row: row.clone() });
                    if let Some((dirs, actions)) = looking_up.get(lc_name.0.as_str()) {
                        // Only the templates the lookup can reach (`LookupDirs`): named after this action, or after a
                        // name the code spells, which any action can pass as `template_name:`.
                        let reached = |n: &Symbol| n.as_str().rsplit_once('/').is_some_and(|(dir, name)| dirs.admits_template(dir, name, actions));
                        let others: Vec<Symbol> = app
                            .views
                            .iter()
                            .map(|v| v.name.clone())
                            .filter(|n| *n != view_name && reached(n))
                            .filter(|n| n.as_str().rsplit_once('/').is_some_and(|(dir, name)| !name.starts_with('_') && !dir.starts_with("layouts") && (name == method.name.as_str() || !actions.iter().any(|a| a == name))))
                            .collect::<crate::det::HashSet<_>>()
                            .into_iter()
                            .collect();
                        for other in others.iter() {
                            views.push((other.clone(), params.clone(), ivars.clone()));
                        }
                    }
                    views.push((view_name, params, ivars));
                }
            }

            if retype && (!flow_ivars.is_empty() || !class_side_flow.is_empty()) {
                // Not nilable for CurrentAttributes, where the writes are
                // the request's own setup and every read runs after them:
                // widening would trade one `has no known type` for a `no
                // known method … on Union { User, Nil }` on the next hop,
                // the controller-wide seed's `strip_nil` reasoning.
                let reseeded = class_state::instance_bindings(flow_ivars, lc.methods(), |_| is_current_attributes);
                let class_reseeded = class_side_flow;
                let reseeded_ctx = Ctx {
                    self_ty: class_ctx.self_ty.clone(),
                    lexical_self: None,
                    ivar_bindings: reseeded,
                    local_bindings: HashMap::default(),
                    tuple_flow: Default::default(),
                    class_objects: Default::default(),
                    query_class_objects: Default::default(),
                    call_site_params: Default::default(),
                    unseen_params: Default::default(),
                    constants: global_constants.clone(), annotate_self_dispatch: false, in_view: false, view_name: None, class_side: false, claimed_macro_template: false, instance_body: false, method_body: false, building_self: false, live_class_locals: Default::default(), has_many_locals: Default::default(), super_method: None, helper_body: class_ctx.helper_body,
                };
                let mut class_side_ctx = reseeded_ctx.clone();
                class_side_ctx.ivar_bindings = class_reseeded;
                for method in lc.methods_mut() {
                    let side = if method.receiver == crate::dialect::MethodReceiver::Class { &class_side_ctx } else { &reseeded_ctx };
                    let mctx = self.seed_method_params(side, &lc_name, method, true);
                    self.body_typer().analyze_method_body(&mut method.body, &mctx);
                }
            }
            views
            });
            for (view, params, ivars) in outputs.into_iter().flatten() {
                if let Some(params) = params { mailer_params_by_view.insert(view.clone(), params); }
                if !ivars.is_empty() { action_ivars_by_view.entry(view).or_default().extend(ivars); }
            }
            start = end;
        }
        drop(_typing_library);
        self.library_class_vars(app);
        // The initializers' top-level statements: top-level Ruby at boot, whose calls type the library methods they reach.
        for stmt in app.boot_program.iter_mut() {
            let mut ctx = Ctx::default();
            ctx.constants = global_constants.clone();
            self.body_typer().analyze_expr(stmt, &ctx);
        }

        // Not the assigning actions' types alone: only UsersController sets lobsters' `@title_class`, and every other page rendered its nil as a `Symbol` (`class="x"`).
        for (layout, (rendering, assigning)) in &layout_presence {
            let Some(map) = layout_ivars_by_view.get_mut(layout) else { continue };
            for (k, ty) in map.iter_mut() {
                // Not nil where another action renders: a method's answer (`action_names`) is no ivar left unassigned.
                if action_names::is_call_key(k) {
                    continue;
                }
                if assigning.get(k).copied().unwrap_or(0) < *rendering && !ty.is_unknown() {
                    *ty = crate::analyze::body::union_of(ty.clone(), Ty::Nil);
                }
            }
        }

        // Hand the channel to the views half. Every production pass
        // refreshes it, so the pass that stamps templates reads the
        // seeds of the bodies as they converged — not of the bodies a
        // round that is still moving happened to leave behind.
        self.view_seeds = Some(ViewSeeds {
            action_ivars_by_view,
            layout_ivars_by_view,
            content_partial_ivars,
            mailer_params_by_view,
            view_feeders,
            controller_resolutions,
        });
    }

    /// The views half: templates, partials, the original test scopes
    /// and `db/seeds.rb`. Seeds come out of the channel the production
    /// half harvested rather than from a fresh walk of the controller
    /// bodies, which is the whole point — by the time templates are
    /// stamped those bodies have converged.
    fn type_views_and_tests(&mut self, app: &mut App, global_constants: &body::ConstScope) {
        let ViewSeeds {
            action_ivars_by_view,
            mut layout_ivars_by_view,
            content_partial_ivars,
            mailer_params_by_view,
            mut view_feeders,
            controller_resolutions,
        } = self.view_seeds.take().expect("view seeds after production");

        // Partial-locals channel: we need action/top-level views analyzed first
        // so their expression types are known at each `render` call site. We
        // then harvest the locals each render passes to the target partial,
        // keying by the partial's view name, and analyze partials with that
        // seed. A partial's own renders seed the partials it renders after
        // Phase 3b, to a fixpoint (see below).
        let mut partial_locals_by_name: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();

        // Renderer → partials-it-renders edges, harvested as views are
        // walked. Drives the ivar propagation below.
        let mut render_edges: HashMap<Symbol, Vec<Symbol>> = HashMap::default();

        let view_ctx_for = |name: &Symbol, ivars: HashMap<Symbol, Ty>| {
            let mut view_ctx = Ctx::default();
            view_ctx.in_view = true; // `yield` here renders to a String
            view_ctx.self_ty = Some(Ty::Class {
                id: ClassId(Symbol::from("ActionView::Base")),
                args: vec![].into(),
            });
            view_ctx.constants = global_constants.clone();
            view_ctx.ivar_bindings = ivars;
            view_ctx.view_name = Some(name.clone());
            if let Some(row) = mailer_params_by_view.get(name) {
                view_ctx.local_bindings.insert(Symbol::from("params"), row.clone());
            }
            view_ctx
        };

        // Phase 3a: action / mailer templates first (not layouts). Rails
        // renders the template, then the layout, in one view context, so
        // `@section_class = "wide"` in the template is visible in the
        // layout. Harvest those writes after typing the template and fold
        // them into the layout seed before layouts are typed.
        let _typing_views = crate::timings::begin("typing: views");
        // The templates type side by side (each against the registry and its own seed); what each one assigns and renders is read after, one by one in view order, since the layouts' seeds and the partials' locals are merges in that order.
        let mut actions: Vec<&mut crate::dialect::View> = app
            .views
            .iter_mut()
            .filter(|view| !is_partial_view_name(&view.name) && !is_layout_view_name(&view.name))
            .collect();
        parallel::map(&mut actions, |view| {
            let ivars = action_ivars_by_view.get(&view.name).cloned().unwrap_or_default();
            let view_ctx = view_ctx_for(&view.name, ivars);
            self.body_typer().analyze_expr(&mut view.body, &view_ctx);
        });
        for view in actions {
            let mut assigned = HashMap::default();
            extract_ivar_assignments(&view.body, &mut assigned);
            if !assigned.is_empty() {
                if let Some(feeders) = view_feeders.get(&view.name) {
                    for feeder in feeders {
                        let Some(res) = controller_resolutions.get(feeder) else {
                            continue;
                        };
                        for layout_name in &res.layouts {
                            let layout_map = layout_ivars_by_view.entry(layout_name.clone()).or_default();
                            for (k, v) in &assigned {
                                let noise = |t: &Ty| t.is_unknown();
                                let merged = match layout_map.remove(k) {
                                    Some(prev) if noise(&prev) => v.clone(),
                                    Some(prev) if noise(v) => prev,
                                    Some(prev) if prev == *v => prev,
                                    Some(prev) => crate::analyze::body::union_of(prev, v.clone()),
                                    None => v.clone(),
                                };
                                layout_map.insert(k.clone(), merged);
                            }
                        }
                    }
                }
            }
            let mut targets = Vec::new();
            extract_partial_render_sites(
                &view.body,
                &view.name,
                &mut partial_locals_by_name,
                &mut targets,
            );
            record_render_edges(&mut render_edges, &view.name, targets);
        }

        // The ivar context each view carries: action views key by their
        // own name, layouts fall through to the layout-ivar union (now
        // including template-assigned ivars).
        let view_ivar_seed = |name: &Symbol| -> HashMap<Symbol, Ty> {
            action_ivars_by_view
                .get(name)
                .or_else(|| layout_ivars_by_view.get(name))
                .cloned()
                .unwrap_or_default()
        };

        let mut layouts: Vec<&mut crate::dialect::View> = app.views.iter_mut().filter(|view| is_layout_view_name(&view.name)).collect();
        parallel::map(&mut layouts, |view| {
            let view_ctx = view_ctx_for(&view.name, view_ivar_seed(&view.name));
            self.body_typer().analyze_expr(&mut view.body, &view_ctx);
        });
        for view in layouts {
            let mut targets = Vec::new();
            extract_partial_render_sites(
                &view.body,
                &view.name,
                &mut partial_locals_by_name,
                &mut targets,
            );
            record_render_edges(&mut render_edges, &view.name, targets);
        }

        // Harvest partial→partial render edges too (comment trees etc.).
        // Partials aren't typed yet, so collection-form renders (`render
        // @x`) won't resolve here — but the string/`partial:` forms that
        // nest in practice resolve by name without types. The throwaway
        // locals map is discarded; only the edges matter.
        for view in &app.views {
            if !is_partial_view_name(&view.name) {
                continue;
            }
            let mut throwaway = HashMap::default();
            let mut targets = Vec::new();
            extract_partial_render_sites(&view.body, &view.name, &mut throwaway, &mut targets);
            record_render_edges(&mut render_edges, &view.name, targets);
        }
        // Not left to the helper's own (unseeded) ivars: Rails mixes helpers into the template's view instance, so their partials read its ivars.
        for view in &app.views {
            let targets = helper_rendered_partials(app, &view.body, &view.name);
            record_render_edges(&mut render_edges, &view.name, targets);
        }
        // A jbuilder template renders its partials through
        // `json.partial!` / `json.array!` and the `partial:` option, not
        // `render`, and its partials read its ivars all the same.
        for (renderer, targets) in crate::lower::jbuilder_to_library::jbuilder_render_edges(app) {
            record_render_edges(&mut render_edges, &renderer, targets);
        }

        // Propagate each renderer's ivar context onto the partials it
        // renders, to a fixpoint so nested partials (a partial rendering a
        // partial) inherit transitively. A renderer's own ivars are its
        // seed (non-partial) or its accumulated partial ivars. `Var` /
        // `Untyped` are dropped on merge — they carry no shape and only
        // pollute the union (mirrors the layout-ivar merge above).
        let mut partial_ivars_by_name: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();
        // Seed the content partials (`render partial: @above`) up front
        // so the fixpoint below propagates their ivars into any further
        // partials they render, just like a statically-resolved edge.
        for (partial, ivars) in content_partial_ivars {
            partial_ivars_by_name.insert(partial, ivars);
        }
        let noise = |t: &Ty| t.is_unknown();
        // Answers whether `entry` gained anything from `ivars`.
        let hand_on = |entry: &mut HashMap<Symbol, Ty>, ivars: &HashMap<Symbol, Ty>| -> bool {
            let mut changed = false;
            for (k, v) in ivars {
                // Noise pollutes a UNION and is dropped there —
                // but dropping it when the partial has no entry
                // at all is worse than keeping it. A `Var` ivar
                // is not a diagnostic in the renderer (an
                // unknown type is not an error); ABSENT is,
                // because the read then has no binding and
                // reports `@room has no known type` in a partial
                // whose renderer is perfectly happy with it.
                // campfire's `rooms/show` seeds `@room` as Var,
                // and its `_invitation` partial — which reads
                // the ivar rather than the local it is handed —
                // was three errors for exactly this.
                if noise(v) && entry.contains_key(k) {
                    continue;
                }
                let merged = match entry.get(k) {
                    Some(prev) if noise(prev) => v.clone(),
                    Some(prev) if prev == v => prev.clone(),
                    Some(prev) => crate::analyze::body::union_of(prev.clone(), v.clone()),
                    None => v.clone(),
                };
                if entry.get(k) != Some(&merged) {
                    entry.insert(k.clone(), merged);
                    changed = true;
                }
            }
            changed
        };
        // The partials an action renders itself, with no view between.
        for (partial, ivars) in action_ivars_by_view.iter().filter(|(name, _)| is_partial_view_name(name)) {
            hand_on(partial_ivars_by_name.entry(partial.clone()).or_default(), ivars);
        }
        // Depth cap guards against a render cycle (`_a` renders `_b`
        // renders `_a`); 16 is far beyond any real partial nesting.
        for _ in 0..16 {
            let mut changed = false;
            for (renderer, partials) in &render_edges {
                let renderer_ivars = if is_partial_view_name(renderer) {
                    partial_ivars_by_name.get(renderer).cloned().unwrap_or_default()
                } else {
                    view_ivar_seed(renderer)
                };
                if renderer_ivars.is_empty() {
                    continue;
                }
                for partial in partials {
                    let entry = partial_ivars_by_name.entry(partial.clone()).or_default();
                    changed |= hand_on(entry, &renderer_ivars);
                }
            }
            if !changed {
                break;
            }
        }

        // Record the ivar context every view renders against — the
        // action's own seed for a view, the propagated union for a
        // partial. Both were just computed to type the bodies; persisting
        // them lets the LOWERER name a `form_with model: @ivar` after the
        // record's own model instead of the view directory. See
        // `App::view_ivar_types`.
        let view_ivar_types: HashMap<Symbol, HashMap<Symbol, Ty>> = app
            .views
            .iter()
            .map(|view| {
                let ivars = if is_partial_view_name(&view.name) {
                    partial_ivars_by_name.get(&view.name).cloned().unwrap_or_default()
                } else {
                    view_ivar_seed(&view.name)
                };
                (view.name.clone(), ivars)
            })
            .map(|(name, mut ivars)| {
                ivars.retain(|k, _| !action_names::is_call_key(k));
                (name, ivars)
            })
            .filter(|(_, ivars)| !ivars.is_empty())
            .collect();
        app.view_ivar_types = view_ivar_types;

        // Close `view_feeders` over the same renderer→partial edges: a
        // partial is fed by whoever feeds its renderers, transitively
        // (same depth-capped fixpoint shape as the ivar propagation
        // above). Runs after the ivar fixpoint so it sees the full edge
        // set; runs regardless of ivar emptiness because feeders matter
        // even when a renderer contributed no typed ivars.
        for _ in 0..16 {
            let mut changed = false;
            for (renderer, partials) in &render_edges {
                let Some(feeders) = view_feeders.get(renderer).cloned() else { continue };
                if feeders.is_empty() {
                    continue;
                }
                for partial in partials {
                    let entry = view_feeders.entry(partial.clone()).or_default();
                    let before = entry.len();
                    entry.extend(feeders.iter().cloned());
                    changed |= entry.len() != before;
                }
            }
            if !changed {
                break;
            }
        }
        app.view_feeders = view_feeders
            .into_iter()
            .map(|(view, feeders)| (view, feeders.into_iter().collect()))
            .collect();
        // Persist the raw renderer→partial edges too — the un-closed
        // half of the render graph, for view↔partial navigation.
        app.render_edges = render_edges.clone();
        app.controller_resolutions = controller_resolutions;

        // Phase 3b: partials. Seed local_bindings from the render-site map
        // and ivar_bindings from the propagated controller context, then
        // analyze.
        let attachable_partial_bindings = crate::lower::attachable::attachable_partial_bindings(app);
        // The bodies as ingested, so a partial whose locals a nested render
        // seeds below retypes from scratch rather than over its first typing.
        // Kept by position, not name: a partial's formats share one (`_boost`
        // is both `.html.erb` and `.json.jbuilder`).
        let untyped_partials: Vec<Option<Expr>> = app
            .views
            .iter()
            .map(|view| is_partial_view_name(&view.name).then(|| view.body.clone()))
            .collect();
        let type_partial = |view: &mut crate::dialect::View, locals_by_name: &HashMap<Symbol, HashMap<Symbol, Ty>>| {
            let mut view_ctx = Ctx::default();
            view_ctx.in_view = true; // `yield` here renders to a String
            view_ctx.view_name = Some(view.name.clone());
            // The view body types against the ActionView context, so
            // implicit-self helper calls (`form_with`, …) dispatch there.
            view_ctx.self_ty = Some(Ty::Class {
                id: ClassId(Symbol::from("ActionView::Base")),
                args: vec![].into(),
            });
            view_ctx.constants = global_constants.clone();
            if let Some(locals) = locals_by_name.get(&view.name) {
                view_ctx.local_bindings = locals.clone();
            }
            // Partials the FRAMEWORK renders, so no site in the app seeds
            // them: `action_text:install` copies `active_storage/blobs/
            // _blob.html.erb` into every app and Action Text renders it
            // for each attachment node. The local is named `blob` after
            // the attachable's partial path, but what Action Text passes
            // is the `ActionText::Attachment` wrapping it — the node's
            // `caption` lives there, everything else delegates to the
            // Blob (`delegate_missing_to :attachable`). The convention is
            // the render site.
            if view.name.as_str() == "active_storage/blobs/_blob" {
                view_ctx.local_bindings.entry(Symbol::from("blob")).or_insert(Ty::Class {
                    id: ClassId(Symbol::from("ActionText::Attachment")),
                    args: vec![].into(),
                });
            }
            // The same framework render site for the app's OWN
            // attachables: `render(partial: to_attachable_partial_path,
            // as: model_name.element)`, so `users/_mention` reads `user`
            // and campfire's `_opengraph_embed` reads `opengraph_embed`.
            // The local is the record (Rails hands the Attachment, which
            // delegates to it; the emitted partial takes the record, and
            // the Attachment's own readers a partial uses — `caption` —
            // are synthesized onto the class as delegations the other
            // way, see `lower::attachable::attachable_partial_bindings`).
            for binding in &attachable_partial_bindings {
                if crate::lower::attachable::partial_view_name(&binding.partial) != view.name.as_str() {
                    continue;
                }
                view_ctx
                    .local_bindings
                    .entry(Symbol::from(binding.local.as_str()))
                    .or_insert(Ty::Class { id: binding.class.clone(), args: vec![].into() });
            }
            // Strict locals (`<%# locals: (notice:, index: 0) -%>`) are always
            // lexical locals inside the partial and shadow ActionView helpers
            // (`notice`, `alert`, `request`, …) even when neither callers nor
            // framework bindings typed them.
            if let Some(strict) = &view.strict_locals {
                for param in strict {
                    view_ctx.local_bindings.entry(param.name.clone()).or_insert(Ty::Untyped);
                }
            }
            if let Some(kwrest) = &view.strict_kwrest {
                view_ctx.local_bindings.insert(
                    kwrest.clone(),
                    Ty::Hash {
                        key: std::sync::Arc::new(Ty::Sym),
                        value: std::sync::Arc::new(Ty::Untyped),
                    },
                );
            }
            if let Some(ivars) = partial_ivars_by_name.get(&view.name) {
                view_ctx.ivar_bindings = ivars.clone();
            }
            self.body_typer().analyze_expr(&mut view.body, &view_ctx);
        };
        // A local a render passes is that local, even where no site types
        // it: Rails mixes the view context's readers beneath a template's
        // locals. Left unbound, a partial's `request` typed as the helper's
        // `ActionDispatch::Request`, and the rounds below handed that on as
        // a known type whenever one partial forwarded `request:` to another.
        // Bound untyped until a call site types it.
        {
            let mut passed: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();
            for view in app.views.iter() {
                extract_partial_render_sites(&view.body, &view.name, &mut passed, &mut Vec::new());
            }
            for (partial, locals) in passed {
                if !is_partial_view_name(&partial) {
                    continue;
                }
                for local in locals.into_keys() {
                    if matches!(local.as_str(), "request" | "params" | "session" | "cookies" | "flash" | "controller") {
                        partial_locals_by_name.entry(partial.clone()).or_default().entry(local).or_insert(Ty::Untyped);
                    }
                }
            }
        }
        // Each partial types against the registry and the seeds above alone, so the partials are typed side by side.
        let mut partials: Vec<&mut crate::dialect::View> = app.views.iter_mut().filter(|view| is_partial_view_name(&view.name)).collect();
        parallel::map(&mut partials, |view| type_partial(view, &partial_locals_by_name));

        // A partial rendered from another partial (`articles/_form`
        // rendering `_field_error`, resource: form.object) takes
        // its locals from that render, which reads only once its renderer
        // is typed. Each round harvests the typed partials' render sites,
        // fills the locals no view or layout typed, and retypes the
        // partials that gained one, until a round fills nothing. A local
        // is filled once, so the rounds end even through a render cycle;
        // the cap bounds them as the ivar propagation's does.
        for _ in 0..16 {
            let mut nested: HashMap<Symbol, HashMap<Symbol, Ty>> = HashMap::default();
            for view in app.views.iter().filter(|view| is_partial_view_name(&view.name)) {
                extract_partial_render_sites(&view.body, &view.name, &mut nested, &mut Vec::new());
            }
            let mut seeded: HashSet<Symbol> = HashSet::default();
            for (partial, locals) in nested {
                if !is_partial_view_name(&partial) {
                    continue;
                }
                let entry = partial_locals_by_name.entry(partial.clone()).or_default();
                for (local, ty) in locals {
                    // Not `Array[unknown]` either: filled once, it would keep
                    // out the `Array[Article]` a later round reads. A seed
                    // that is itself `Array[unknown]` (`items: []`) gives way
                    // to a known one; once known, a local is never refilled.
                    // Still bind an absent local as Untyped when a render site
                    // passes it with an unknown type so it shadows ActionView
                    // helpers of the same name (`alert`, `notice`, `request`).
                    if ty.mentions_unknown() {
                        if !entry.contains_key(&local) {
                            entry.insert(local, Ty::Untyped);
                            seeded.insert(partial.clone());
                        }
                        continue;
                    }
                    if entry.get(&local).is_some_and(|prev| !prev.mentions_unknown()) {
                        continue;
                    }
                    entry.insert(local, ty);
                    seeded.insert(partial.clone());
                }
            }
            if seeded.is_empty() {
                break;
            }
            let mut retype: Vec<(&mut crate::dialect::View, &Expr)> = app
                .views
                .iter_mut()
                .zip(&untyped_partials)
                .filter_map(|(view, untyped)| match untyped {
                    Some(body) if seeded.contains(&view.name) => Some((view, body)),
                    _ => None,
                })
                .collect();
            parallel::map(&mut retype, |(view, untyped)| {
                view.body = untyped.clone();
                type_partial(view, &partial_locals_by_name)
            });
        }
        let outside = jbuilder_locals::outside_sites(app, &partial_locals_by_name);
        jbuilder_locals::settle(&mut app.views, &app.models, &outside, &untyped_partials, &type_partial);
        // Record the render-site local types on the App. They already
        // seeded each partial's body typing above; persisting them is
        // what lets the view LOWERER stamp the same fact into the
        // emitted signature instead of re-guessing a param's type from
        // its name. See `App::partial_local_types`.
        app.partial_local_types = partial_locals_by_name
            .iter()
            .map(|(view, locals)| (view.clone(), locals.clone()))
            .collect();
        drop(_typing_views);

        // Type the ORIGINAL test scopes, before source contracts inspect
        // them. Emission later clones/rewrites these bodies; it is too late
        // for that typing to establish a source admission fact.

        let _typing_tests = crate::timings::begin("typing: tests");
        self.type_test_modules(app, &global_constants);

        // Seeds body (db/seeds.rb). Top-level Ruby: no `self`, no
        // ivars, no before-action scaffolding. Just an expression
        // that references model classes. Types so that Send effects
        // flow (DbWrite on `Article.create!`, DbRead on
        // `Article.count`), which the emitter uses for await
        // placement under async adapters. Effects themselves are
        // stamped once after the typing fixpoint.
        if let Some(expr) = app.seeds.as_mut() {
            let mut ctx = Ctx::default();
            ctx.constants = global_constants.clone();
            self.body_typer().analyze_expr(expr, &ctx);
        }
        drop(_typing_tests);
    }


    /// Build a per-method `Ctx` by cloning `base` and seeding
    /// `local_bindings` with parameter types harvested from
    /// `inferred_params`. When no entry exists for the (class, method)
    /// pair, the params stay unbound and the body-typer falls back to
    /// `Ty::Var` for `Var { name }` reads — same as before any
    /// inference ran. Each fixpoint iteration that refines a param's
    /// type makes the next typing pass see a more concrete binding.
    /// The parameter type a SIGNATURE declares for this method.
    ///
    /// `sig` blocks and `sig/**/*.rbs` land in the same table, so this
    /// covers both. Matched by name before position: a signature names
    /// its parameters and so does the `MethodDef`, and for keyword
    /// arguments the two orders can differ.
    ///
    /// `positional` is the parameter's index among the method's
    /// POSITIONAL parameters, or `None` for a keyword or rest one. The
    /// position fallback counts only the declared positional parameters:
    /// the table is keyed by name alone, so a signature may belong to a
    /// different arity (a concern's instance method and the class method
    /// it contributes share a name), and reading a declared KEYWORD
    /// parameter as the def's first positional one typed `variants` as
    /// `bool`.
    ///
    /// Used only where inference has nothing better — see the call
    /// sites. A declaration is worth reading where inference runs out,
    /// which for a parameter is the common case: its type is a fact
    /// about the CALLERS, and a private helper nobody calls from a
    /// typed site has none.
    fn declared_param_ty(
        &self,
        class_id: &ClassId,
        method: &Symbol,
        positional: Option<usize>,
        name: &Symbol,
    ) -> Option<Ty> {
        let cls = self.classes.get(class_id)?;
        let ty = cls
            .instance_methods
            .get(method)
            .or_else(|| cls.class_methods.get(method))?;
        let Ty::Fn(fn_ty) = ty else { return None };
        let params = &fn_ty.params;
        let found = params.iter().find(|p| p.name == *name).or_else(|| {
            let n = positional?;
            params
                .iter()
                .filter(|p| matches!(p.kind, crate::ty::ParamKind::Required | crate::ty::ParamKind::Optional))
                .nth(n)
        })?;
        (!matches!(*found.ty, Ty::Var { .. } | Ty::Untyped)).then(|| (*found.ty).clone())
    }

    /// Whether a signature says this parameter is `untyped`, in as many
    /// words. That is a statement, unlike an unannotated parameter (whose
    /// slot is an inference gap): the author opted the parameter out of
    /// typing, and what the call sites happen to pass says nothing about
    /// what the body must accept. `#: (untyped, untyped) -> bool` on a
    /// comparator that is handed Money, Integers and Strings is the shape.
    fn declared_untyped_param(
        &self,
        class_id: &ClassId,
        method: &Symbol,
        positional: Option<usize>,
        name: &Symbol,
    ) -> bool {
        if !self.declared_signatures.contains(&(class_id.clone(), method.clone())) {
            return false;
        }
        let Some(cls) = self.classes.get(class_id) else { return false };
        let Some(Ty::Fn(fn_ty)) =
            cls.instance_methods.get(method).or_else(|| cls.class_methods.get(method))
        else {
            return false;
        };
        fn_ty.params
            .iter()
            .find(|p| p.name == *name)
            .or_else(|| {
                let n = positional?;
                fn_ty.params
                    .iter()
                    .filter(|p| matches!(p.kind, crate::ty::ParamKind::Required | crate::ty::ParamKind::Optional))
                    .nth(n)
            })
            .is_some_and(|p| matches!(*p.ty, Ty::Untyped))
    }

    /// `dsl_macro_host`: model and library-class concern hosts may declare
    /// first-class DSL macros (`has_markdown` on `ActionText::HasMarkdown`).
    /// Controllers and test modules do not — keep their diagnostics.
    // Not typed from a write whose value has no type yet (a writer no call reaches), nor as a lone nil: the default alone says nothing of what a writer stores.
    fn library_class_vars(&mut self, app: &App) {
        fn writes(e: &Expr, out: &mut HashMap<Symbol, Ty>) {
            if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } = &*e.node
                && let Some(cvar) = name.as_str().strip_prefix("@@")
                && let Some(ty) = Analyzer::class_object_expr_ty(value).filter(|t| !t.is_open() && !matches!(t, Ty::Untyped))
            {
                let key = Symbol::from(cvar);
                let joined = match out.remove(&key) {
                    Some(old) => union_of(old, ty),
                    None => ty,
                };
                out.insert(key, joined);
            }
            e.node.for_each_child(&mut |c| writes(c, out));
        }
        for lc in app.library_classes.iter().filter(|lc| !app.models.iter().any(|m| m.name == lc.name)) {
            let mut vars: HashMap<Symbol, Ty> = HashMap::default();
            for init in lc.ran.variables() {
                writes(init, &mut vars);
            }
            // Not `SelfInstance`: an initializer's `new` builds the declaring class, read the same from a subclass.
            let declaring = Ty::Class { id: lc.name.clone(), args: vec![].into() };
            for ty in vars.values_mut() {
                *ty = ty.subst_self(&declaring);
            }
            for method in lc.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Class) {
                writes(&method.body, &mut vars);
            }
            let cls = self.classes.entry(lc.name.clone()).or_default();
            for (name, ty) in vars {
                if ty == Ty::Nil {
                    cls.class_vars.remove(&name);
                } else {
                    cls.class_vars.insert(name, ty);
                }
            }
        }
    }

    fn module_self_types(classes: &HashMap<ClassId, ClassInfo>, app: &App, resolver: &ConstResolver) -> HashMap<ClassId, (ClassId, Ty)> {
        let mut includes: HashMap<_, _> = classes.iter().map(|(id, c)| (id, c.includes.clone())).collect();
        // Library prepends are retained calls; membership shares the instance lookup side.
        let bodies = app.library_classes.iter().map(|c| (&c.name, c.calls().collect::<Vec<_>>()))
            .chain(app.models.iter().map(|m| (&m.name, m.body.iter().filter_map(|item| match item { ModelBodyItem::Unknown { expr, .. } => Some(expr), _ => None }).collect())));
        for (owner, calls) in bodies {
            for call in calls {
                if let ExprNode::Send { recv, method, args, .. } = &*call.node {
                    if method.as_str() != "prepend" || !recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) { continue; }
                    for arg in args {
                        if let ExprNode::Const { path } = &*arg.node {
                            // Not by its span alone: a top-level mixin's opening writes the module rooted, at a span no reference is indexed at.
                            let rooted = (path.first().is_some_and(|p| p.as_str().is_empty()) && arg.decisions & crate::expr::GENERATED_CONST_REF != 0)
                                .then(|| ClassId(Symbol::from(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::"))))
                                .filter(|id| classes.contains_key(id));
                            if let Some(id) = resolver.namespace(arg.span, path).cloned().or(rooted) { includes.entry(owner).or_default().push(id); }
                        }
                    }
                }
            }
        }
        let mut hosts: HashMap<ClassId, Vec<Ty>> = HashMap::default();
        for (host, info) in classes {
            for class_side in [false, true] {
                if !class_side && info.is_module { continue; }
                let value = Ty::Class { id: host.clone(), args: vec![].into() };
                let value = if class_side { Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![value].into() } } else { value };
                let mut pending = vec![(host, class_side)];
                let mut seen = BTreeSet::new();
                while let Some((id, side)) = pending.pop() {
                    if !seen.insert((id, side)) { continue; }
                    let Some(class) = classes.get(id) else { continue };
                    if !side && class.is_module && id != host { hosts.entry(id.clone()).or_default().push(value.clone()); }
                    pending.extend(class.parent.iter().map(|p| (p, side)));
                    let mixins = if side { &class.class_method_extensions } else { &includes[id] };
                    pending.extend(mixins.iter().map(|m| (m, false)));
                }
            }
        }
        let lookup = app.sole_includer_of_modules();
        hosts.into_iter().map(|(id, values)| {
            let owner = lookup.get(&id).cloned().unwrap_or_else(|| id.clone());
            (id, (owner, body::union_many(values)))
        }).collect()
    }

    fn analyze_method_with_defaults(
        &self,
        base: &Ctx,
        owner: &ClassId,
        method: &mut crate::dialect::MethodDef,
        dsl_macro_host: bool,
    ) {
        // Defaults run on the method's self and can read earlier arguments.
        // Seed again so the body sees the inferred types of omitted arguments.
        let mut ctx = self.seed_method_params(base, owner, method, dsl_macro_host);
        if method.params.iter().any(|p| p.default.is_some()) {
            // Walking backwards leaves exactly the earlier parameters in
            // scope. A later name can still be a bare call on self here.
            if let Some(block) = &method.block_param {
                ctx.local_bindings.remove(&block.name);
            }
            for param in method.params.iter_mut().rev() {
                ctx.local_bindings.remove(&param.name);
                ctx.class_objects.remove(&param.name);
                ctx.query_class_objects.remove(&param.name);
                ctx.unseen_params.remove(&param.name);
                if let Some(default) = &mut param.default {
                    self.body_typer().analyze_expr(default, &ctx);
                }
            }
            ctx = self.seed_method_params(base, owner, method, dsl_macro_host);
        }
        self.body_typer().analyze_method_body(&mut method.body, &ctx);
    }

    fn seed_method_params(
        &self,
        base: &Ctx,
        class_id: &ClassId,
        method: &crate::dialect::MethodDef,
        dsl_macro_host: bool,
    ) -> Ctx {
        let key = (class_id.clone(), method.name.clone(), method.receiver);
        let observed = self.inferred_params.get(&key);
        let mut ctx = base.clone();
        ctx.class_side = matches!(method.receiver, crate::dialect::MethodReceiver::Class);
        ctx.instance_body = !ctx.class_side;
        ctx.method_body = true;
        ctx.super_method = Some((class_id.clone(), method.name.clone(), ctx.class_side));
        if ctx.instance_body {
            self.action_names.bind(&mut ctx.ivar_bindings, class_id, &method.name);
            // Seed `@view_context` for `Turbo::Streams::TagBuilder` instance
            // methods and modules whose sole includer is `Turbo::Streams::TagBuilder`
            // (so `ctx.self_ty` is `Turbo::Streams::TagBuilder`). A module also
            // included into a class other than `TagBuilder` keeps itself as its
            // lookup owner (`module_self_types` / `sole_includer_of_modules`),
            // so bare `action(...)` and `@view_context.*` calls fail honestly.
            if matches!(
                ctx.self_ty.as_ref(),
                Some(Ty::Class { id, .. })
                    if id.0.as_str() == crate::ingest::load_hooks::TURBO_STREAMS_TAG_BUILDER_CLASS
            ) {
                ctx.ivar_bindings
                    .entry(Symbol::from("view_context"))
                    .or_insert_with(|| Ty::Class {
                        id: ClassId(Symbol::from("Turbo::Streams::ViewContext")),
                        args: vec![].into(),
                    });
            }
        }
        // A Module hook's implicit self mixes in while the includer's body loads; an explicit existing class is still a live change
        ctx.building_self = ctx.class_side
            && matches!(
                method.name.as_str(),
                "included" | "extended" | "prepended" | "inherited" | "append_features" | "prepend_features" | "extend_object"
            );
        // Class-method bodies named after a first-class model DSL
        // (`has_markdown`, `has_rich_text`, …) are macro templates —
        // association/`scope` leftovers inside them are claimed at
        // call sites by the dedicated lowerer, not typed as live
        // ActiveRecord::Base sends. Library-class concerns are hosts
        // too (`ActionText::HasMarkdown`); controllers are not.
        ctx.claimed_macro_template = dsl_macro_host
            && ctx.class_side
            && matches!(
                method.name.as_str(),
                "generates_token_for"
                    | "has_one_attached"
                    | "has_many_attached"
                    | "has_rich_text"
                    | "has_markdown"
                    | "has_secure_token"
                    | "has_secure_password"
                    | "has_json"
                    | "typed_store"
                    | "broadcasts_to"
            );
        let mut positional_seen = 0usize;
        for (i, param) in method.params.iter().enumerate() {
            let is_positional = !param.keyword && !param.rest && !param.from_keyword;
            let positional = is_positional.then_some(positional_seen);
            positional_seen += usize::from(is_positional);
            if self.declared_untyped_param(class_id, &method.name, positional, &param.name) {
                ctx.local_bindings.insert(param.name.clone(), Ty::Untyped);
                continue;
            }
            let seeded = if param.rest && !param.keyword && !param.forwarding {
                let elem = rest_element(observed.map(|v| v.get(i..).unwrap_or_default()).unwrap_or_default());
                Some(Ty::Array { elem: std::sync::Arc::new(elem) })
            } else {
                param_ty_with_default(observed.and_then(|v| v.get(i)).cloned(), param.default.as_ref(), self.defaulted(&key, i, param_keyword(param)))
            };
            let ty = prefer_declared(
                self.declared_param_ty(class_id, &method.name, positional, &param.name),
                seeded,
            );
            if let Some(ty) = ty {
                ctx.local_bindings.insert(param.name.clone(), ty);
            }
        }
        // simple_form's `attempt_mapping(input_name, Object)` and `attempt_mapping(input_name, namespace.constantize)`.
        for (i, param) in method.params.iter().enumerate() {
            if self.class_object_params.contains(&(class_id.clone(), method.receiver, method.name.clone(), i)) {
                ctx.query_class_objects.insert(param.name.clone());
            }
        }
        // An indexed module's Ruby callback gets its host as a Module object,
        // even when the hook is dormant and no explicit call site supplies types.
        if ctx.class_side && self.classes.get(class_id).is_some_and(|c| c.is_module)
            && matches!(method.name.as_str(), "included" | "prepended" | "append_features" | "prepend_features")
        {
            if let Some(param) = method.params.first().filter(|p| !p.keyword && !p.rest) {
                ctx.class_objects.insert(param.name.clone());
            }
        }
        // Ruby calls `inherited(subclass)` on a class with the new Class:
        // `def self.inherited`, or an extension module's `def inherited`
        // (which runs `subclass.class_eval { ... }` for each class that
        // extends the module).
        if method.name.as_str() == "inherited"
            && (ctx.class_side || self.classes.get(class_id).is_some_and(|c| c.is_module))
            && let Some(param) = method.params.first().filter(|p| !p.keyword && !p.rest)
        {
            ctx.class_objects.insert(param.name.clone());
        }
        if let Some(bp) = &method.block_param {
            ctx.local_bindings.insert(bp.name.clone(), captured_block_ty());
        }
        // Not left unresolved: Ruby reads an ivar nothing writes as nil, as an action's (`app_written_ivars`). Only what
        // could write this object's: its own class's side, its parents' and subclasses', and any module's
        // (Devise's `Models.config` readers on `User`, whose writers nothing calls).
        if let Some(writes) = &self.class_ivar_writes
            && writes.classes.contains_key(class_id)
        {
            let side = matches!(method.receiver, crate::dialect::MethodReceiver::Class);
            let mut reads = BTreeSet::new();
            collect_ivar_reads(&method.body, &mut reads);
            for name in reads {
                if !name.as_str().starts_with('_') && !ctx.ivar_bindings.contains_key(&name) && !writes.may_write(class_id, side, &name) {
                    ctx.ivar_bindings.insert(name, Ty::Nil);
                }
            }
        }
        let rebound = body::rebound_locals(&method.body);
        ctx.call_site_params = method.params.iter()
            .filter(|p| !p.rest && !rebound.contains(&p.name) && observed.is_some())
            .map(|p| p.name.clone())
            .collect();
        // Before the first unification no row exists; in the production
        // rounds after it, a row whose slot is still pending (`Var`) names
        // callers whose argument is not typed yet. A method no call site
        // reaches has no row then, and keeps its default from round one.
        let unseen_slot = |i: usize| match observed {
            None => self.seeding_unseen_params,
            Some(row) => self.deferring_pending_slots && row.get(i).is_none_or(|t| matches!(t, Ty::Var { .. })),
        };
        if self.seeding_unseen_params || (self.deferring_pending_slots && observed.is_some()) {
            let or_assigned = body::or_assigned_locals(&method.body);
            ctx.unseen_params = method.params.iter().enumerate()
                .filter(|(i, p)| !p.rest && !rebound.contains(&p.name) && or_assigned.contains(&p.name) && unseen_slot(*i))
                .filter(|(_, p)| !ctx.local_bindings.contains_key(&p.name))
                .map(|(_, p)| p.name.clone())
                .collect();
            if self.seeding_unseen_params && !ctx.unseen_params.is_empty() {
                self.unseen_or_assign_classes.lock().unwrap_or_else(|e| e.into_inner()).insert(class_id.clone());
            }
        }
        ctx
    }

    /// As `seed_method_params`, but for a controller `Action` — whose
    /// params are a `Row` (ordered name→Ty map) rather than a
    /// `MethodDef`. Controller helper methods (`period(query)`,
    /// `paginate(rel)`) take real Ruby params whose types are only
    /// known from their call sites; without seeding them the body
    /// types every param read as `Var`, so the method's return type
    /// (`query.where(...)`) never resolves. Routed actions have empty
    /// param rows, so this is a no-op for them.
    fn seed_action_params(
        &self,
        base: &Ctx,
        class_id: &ClassId,
        origin: Option<&ClassId>,
        action_name: &Symbol,
        params: &Row,
        kw_params: &[(Symbol, Option<crate::expr::Expr>)],
        block_param: Option<&Symbol>,
        rest_param: Option<&Symbol>,
    ) -> Ctx {
        let own = self.inferred_params.get(&(class_id.clone(), action_name.clone(), MethodReceiver::Instance));
        let from_origin = origin
            .and_then(|m| self.inferred_params.get(&(m.clone(), action_name.clone(), MethodReceiver::Instance)));
        let mut ctx = base.clone();
        self.action_names.bind(&mut ctx.ivar_bindings, class_id, action_name);
        ctx.method_body = true;
        ctx.instance_body = true;
        for (i, name) in params.fields.keys().enumerate() {
            if self.declared_untyped_param(class_id, action_name, Some(i), name) {
                ctx.local_bindings.insert(name.clone(), Ty::Untyped);
                continue;
            }
            let observed = [own, from_origin]
                .into_iter()
                .flatten()
                .filter_map(|v| v.get(i).cloned())
                .filter(|t| !matches!(t, Ty::Var { .. }))
                .reduce(unify_param_ty);
            let ty = prefer_declared(
                self.declared_param_ty(class_id, action_name, Some(i), name),
                observed,
            );
            if let Some(ty) = ty {
                ctx.local_bindings.insert(name.clone(), ty);
            }
        }
        // Keyword params sit beside the positional row rather than in
        // it, and a call site passes them by NAME — so there is no
        // index to read an observation from. The declaration is the
        // only source, which is the case the signature readers exist
        // for.
        for (name, _) in kw_params.iter() {
            if ctx.local_bindings.contains_key(name) {
                continue;
            }
            if let Some(ty) =
                self.declared_param_ty(class_id, action_name, None, name)
            {
                ctx.local_bindings.insert(name.clone(), ty);
            }
        }
        if let Some(bp) = block_param {
            ctx.local_bindings.insert(bp.clone(), captured_block_ty());
        }
        // `*rest` is always an Array. Its elements stay untyped: call
        // sites record argument types by position, and only the first
        // vararg lands on the rest's position (see the signature stamp).
        if let Some(rest) = rest_param {
            ctx.local_bindings
                .insert(rest.clone(), Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
        }
        ctx
    }

    /// Types an action's defaults, and binds its optional positional
    /// parameters in `ctx`, the body's, as `seed_method_params` binds a
    /// method's: what the call sites pass, joined with the default only
    /// where a call may leave the slot to it. A `p ||= v` over a slot no
    /// call site has typed yet is left untyped (`Ctx::unseen_params`).
    fn analyze_action_defaults(&self, action: &mut crate::dialect::Action, ctx: &mut Ctx, class_id: &ClassId, origin: Option<&ClassId>) {
        // A concern method spliced in keeps its sites under the module's key.
        let keys: Vec<ParamKey> = [Some(class_id), origin]
            .into_iter()
            .flatten()
            .map(|c| (c.clone(), action.name.clone(), MethodReceiver::Instance))
            .collect();
        let rows: Vec<&Vec<Ty>> = keys.iter().filter_map(|k| self.inferred_params.get(k)).collect();
        let observed = |slot: usize| {
            rows.iter()
                .filter_map(|v| v.get(slot).cloned())
                .filter(|t| !matches!(t, Ty::Var { .. }))
                .reduce(unify_param_ty)
        };
        let required = action.params.fields.len();
        for (j, (name, default)) in action.opt_params.iter_mut().enumerate() {
            self.body_typer().analyze_expr(default, ctx);
            // Not the default alone: a helper no typed site calls keeps
            // the parameter unbound, as it was before any row existed.
            if rows.is_empty() || ctx.local_bindings.contains_key(name) {
                continue;
            }
            let slot = required + j;
            let defaulted = keys.iter().any(|k| self.defaulted(k, slot, None));
            if let Some(ty) = param_ty_with_default(observed(slot), Some(&*default), defaulted) {
                ctx.local_bindings.insert(name.clone(), ty);
            }
        }
        let rebound = body::rebound_locals(&action.body);
        let positional: Vec<&Symbol> = action.params.fields.keys().chain(action.opt_params.iter().map(|(n, _)| n)).collect();
        if !rows.is_empty() {
            ctx.call_site_params = positional.iter().filter(|n| !rebound.contains(**n)).map(|n| (*n).clone()).collect();
        }
        if self.seeding_unseen_params || (self.deferring_pending_slots && !rows.is_empty()) {
            let unseen_slot = |i: usize| {
                if rows.is_empty() {
                    self.seeding_unseen_params
                } else {
                    rows.iter().all(|row| row.get(i).is_none_or(|t| matches!(t, Ty::Var { .. })))
                }
            };
            let or_assigned = body::or_assigned_locals(&action.body);
            ctx.unseen_params = positional.iter().enumerate()
                .filter(|(i, n)| !rebound.contains(**n) && or_assigned.contains(**n) && unseen_slot(*i))
                .filter(|(_, n)| !ctx.local_bindings.contains_key(**n))
                .map(|(_, n)| (*n).clone())
                .collect();
            if self.seeding_unseen_params && !ctx.unseen_params.is_empty() {
                self.unseen_or_assign_classes.lock().unwrap_or_else(|e| e.into_inner()).insert(class_id.clone());
            }
        }
        // Not bound in the body: no call-site row reaches a keyword.
        let mut kw_ctx = ctx.clone();
        for (name, default) in action.kw_params.iter_mut() {
            let Some(default) = default else { continue };
            self.body_typer().analyze_expr(default, &kw_ctx);
            if !kw_ctx.local_bindings.contains_key(name)
                && let Some(ty) = default.ty.clone().filter(|t| !matches!(t, Ty::Var { .. }))
            {
                kw_ctx.local_bindings.insert(name.clone(), ty);
            }
        }
    }

    fn capture_inference_sig(&self) -> InferenceSig {
        let mut instance = HashMap::with_capacity_and_hasher(self.classes.len(), Default::default());
        let mut class_methods = HashMap::with_capacity_and_hasher(self.classes.len(), Default::default());
        // The tables are copied side by side and written in class order.
        let classes: Vec<(&ClassId, &ClassInfo)> = self.classes.iter().collect();
        let copies = crate::par::map_chunked(&classes, |(_, cls)| (cls.instance_methods.clone(), cls.class_methods.clone()));
        for ((id, _), (instance_methods, class_method_table)) in classes.iter().zip(copies) {
            instance.insert((*id).clone(), instance_methods);
            class_methods.insert((*id).clone(), class_method_table);
        }
        InferenceSig {
            instance,
            class_methods,
            params: self.inferred_params.clone(),
        }
    }

    fn capture_dirty_hints(&self) -> DirtyHints {
        let mut block_value = HashMap::with_capacity_and_hasher(self.classes.len(), Default::default());
        for (id, cls) in &self.classes {
            if !cls.block_value_methods.is_empty() {
                block_value.insert(id.clone(), cls.block_value_methods.clone());
            }
        }
        DirtyHints {
            sig: self.capture_inference_sig(),
            block_value,
        }
    }

    /// Pin what oscillates since `prev` before the loop's signature check (`oscillation`).
    fn settle_oscillations(&mut self, prev: &InferenceSig) {
        self.settle.returns(&mut self.classes, &prev.instance, &prev.class_methods);
        self.settle.params(&mut self.inferred_params, &prev.params);
    }

    fn inference_matches(&self, prev: &InferenceSig) -> bool {
        if self.classes.len() != prev.instance.len() || self.inferred_params != prev.params {
            return false;
        }
        let classes: Vec<(&ClassId, &ClassInfo)> = self.classes.iter().collect();
        crate::par::map_chunked(&classes, |(id, cls)| {
            prev.instance.get(*id) == Some(&cls.instance_methods) && prev.class_methods.get(*id) == Some(&cls.class_methods)
        })
        .into_iter()
        .all(|same| same)
    }

    /// Block-value verdicts stay on [`DirtyHints`], not [`InferenceSig`],
    /// so convergence fingerprinting cannot accidentally absorb them.
    /// The fixpoint still waits on them: a missing prior entry matches
    /// only an empty current set.
    fn block_value_matches(&self, prev: &DirtyHints) -> bool {
        for (id, cls) in &self.classes {
            match prev.block_value.get(id) {
                Some(methods) if methods == &cls.block_value_methods => {}
                None if cls.block_value_methods.is_empty() => {}
                _ => return false,
            }
        }
        for id in prev.block_value.keys() {
            if !self.classes.contains_key(id) {
                return false;
            }
        }
        true
    }

    /// The classes a retype round actually has to walk: `None` for
    /// "walk everything", `Some(set)` for the change frontier the
    /// harvest just produced, closed over everything that reads it.
    ///
    /// What makes the narrowing sound is that the body typer is a
    /// function of (body, registry, seeds). A class whose own registry
    /// entry and param row did not move, and which calls nothing that
    /// moved, retypes to exactly what it already says — so the pass
    /// can skip its `analyze_expr` and still harvest the same types
    /// out of its trees. The frontier is therefore closed over:
    ///
    /// * **inheritance and inclusion**, because a class answers its
    ///   parent's and its modules' methods as its own (only the module
    ///   side is folded into the registry) and a subclass controller
    ///   SEEDS its actions from its ancestors' harvested bindings; and
    /// * **the reverse call graph**, because a caller reads a callee's
    ///   return. One hop of readers is enough: the registry only moves
    ///   at harvest time, so a reader's own callers see no new answer
    ///   until the next round harvests this one.
    ///
    /// Campfire's rounds move 191 → 89 → 44 → 29 → 13 → 2 classes, and
    /// the tail is the Opengraph/Current/Nokogiri chain — a full retype
    /// per link.
    fn dirty_classes_for_retype(
        &self,
        app: &App,
        prev: &DirtyHints,
    ) -> Option<crate::det::HashSet<ClassId>> {
        dirty_classes_for_retype(
            app,
            &self.classes,
            &self.inferred_params,
            &self.callers_by_target,
            prev,
        )
    }

    /// Walk every model + library_class method body and write its
    /// inferred body type into `self.classes[class].instance_methods`
    /// (or `class_methods` for `def self.x`). Conservative on widening:
    /// only updates the registry when the harvested type is more
    /// specific than what's already there (concrete > Ty::Var; existing
    /// RBS-derived `Ty::Fn` is preserved — its return is already what
    /// dispatch resolves to via `unwrap_fn_ret`). Skip methods whose
    /// body is `Ty::Var` (no information gained).
    fn harvest_returns_to_registry(&mut self, app: &App, harvest_tests: bool) {
        self.harvest_method_returns(app, harvest_tests);
        // Rails' `helper_method :name` makes a controller (or concern)
        // method callable from templates. The names were ingested from
        // both spellings (`App::view_visible_controller_methods`); the
        // TYPES are the methods' harvested returns, copied onto the view
        // context each round so a template's `authenticated?` resolves
        // — the authentication generator's shape, in every Rails 8 app.
        let view_ctx = ClassId(Symbol::from("ActionView::Base"));
        let helpers = registry::view::InstanceHelpers::of(app);
        // The selected helper owner is projected below.
        let wanted: Vec<&Symbol> = app
            .view_visible_controller_methods
            .iter()
            .filter(|name| !app.helper_method_index.get(*name).is_some_and(|owner| helpers.has(name, owner)))
            .collect();
        // Each name takes the answer of the first owner that has one,
        // controllers first. One walk of the owners answers every name:
        // the writes below are each to its own name, so none changes
        // another name's answer.
        let mut answers: HashMap<&Symbol, Ty> = HashMap::default();
        let mut pending: crate::det::HashSet<&Symbol> = wanted.iter().copied().collect();
        let owners = app.controllers.iter().map(|c| &c.name).chain(app.library_classes.iter().map(|lc| &lc.name));
        for c in owners.filter_map(|cid| self.classes.get(cid)) {
            if pending.is_empty() {
                break;
            }
            pending.retain(|name| match c.instance_methods.get(*name) {
                Some(ty) => {
                    answers.insert(name, ty.clone());
                    false
                }
                None => true,
            });
        }
        for name in wanted {
            // Not the first controller's: each action's answer is its own, and a helper module's call may be any of them.
            if let Some(ty) = self.action_names.anywhere(name).or_else(|| answers.remove(name)) {
                self.classes.entry(view_ctx.clone()).or_default().instance_methods.insert(name.clone(), ty);
            }
        }
        // Rails helper lookup has already selected an owner. Copy that
        // owner's full entry, including unknown returns and declared
        // signatures, rather than preserving a framework or another
        // included module's answer for the same spelling.
        for (name, owner) in &app.helper_method_index {
            if !helpers.has(name, owner) {
                continue;
            }
            let ty = self.classes.get(owner)
                .and_then(|c| c.instance_methods.get(name)).cloned();
            let folded_class_method = self.concern_folded.get(&view_ctx)
                .is_some_and(|(_, names)| names.contains(name));
            let view = self.classes.entry(view_ctx.clone()).or_default();
            if folded_class_method {
                // Including a helper does not expose its singleton methods.
                view.class_methods.remove(name);
            }
            if !self.declared_signatures.contains(&(view_ctx.clone(), name.clone()))
                && let Some(ty) = ty
            {
                view.instance_methods.insert(name.clone(), ty);
            }
        }
    }

    fn harvest_one_model(&mut self, model: &Model, schema: &crate::schema::Schema) {
        let class_id = &model.name;
        for (name, ty) in crate::lower::model_to_library::markers::readonly_attr_types(model) {
            self.classes.entry(class_id.clone()).or_default().instance_methods.insert(name, ty);
        }
        let scope_names: crate::det::HashSet<Symbol> =
            model.scopes().map(|s| s.name.clone()).collect();
        for method in model.methods() {
            let ret = self.method_return_ty(class_id, method);
            let target = match method.receiver {
                crate::dialect::MethodReceiver::Instance => {
                    &mut self.classes.entry(class_id.clone()).or_default().instance_methods
                }
                crate::dialect::MethodReceiver::Class => {
                    &mut self.classes.entry(class_id.clone()).or_default().class_methods
                }
            };
            // A class method whose body tail is a query-builder
            // chain declares `Relation { of: Self }` to callers —
            // the same relation type a scope seeds — overriding
            // the body's `Array<Self>` typing (inside the body the
            // chain keeps the inline-chain Array representation;
            // the relation type is introduced at the boundary).
            // This is what lets `Story.recent.for_user(u)`
            // delegate `for_user` on the relation receiver.
            if method.receiver == crate::dialect::MethodReceiver::Class
                && body_tail_yields_relation(&method.body, class_id, &scope_names)
            {
                Self::insert_inferred_return(
                    target,
                    &method.name,
                    Ty::Relation { of: class_id.clone() },
                );
                self.classes
                    .entry(class_id.clone())
                    .or_default()
                    .relation_derived
                    .insert(method.name.clone());
                continue;
            }
            // …and the half that TERMINATES the chain rather than
            // extending it: `def self.original; order(:created_at)
            // .first; end` returns a record, not a relation, but it
            // is just as much a query over this model and Rails
            // delegates it on a relation receiver the same way.
            // Marked `relation_derived` so that delegation can tell
            // it apart from a class method that merely happens to
            // return a record.
            if method.receiver == crate::dialect::MethodReceiver::Class {
                if let Some(kind) =
                    body_tail_terminal_kind(&method.body, class_id, &scope_names)
                {
                    Self::insert_inferred_return(
                        target,
                        &method.name,
                        instantiate_return_kind(kind, class_id),
                    );
                    self.classes
                        .entry(class_id.clone())
                        .or_default()
                        .relation_derived
                        .insert(method.name.clone());
                    continue;
                }
            }
            Self::register_method_return(target, &method.name, ret.as_ref());
        }
        self.harvest_model_aliases(model, schema);
    }

    /// A model's `alias new old` answers as what it copies: the lowering
    /// gives the model that copy (`resolve_model_aliases`), so a caller
    /// elsewhere in the app (`@goods_in.items` over
    /// `alias items goods_in_items`) dispatches to it. An alias the
    /// lowering refuses stays unknown.
    ///
    /// A synthesized reader's type comes from its declaration, not from
    /// the registry entry of its name: a later `alias comments author`
    /// writes that entry, and an earlier `alias saved_comments comments`
    /// still copies the association reader, on every harvest.
    fn harvest_model_aliases(&mut self, model: &Model, schema: &crate::schema::Schema) {
        use crate::lower::model_to_library::{model_aliases, AliasSource};
        let class_id = &model.name;
        let aliases = {
            let known = self.classes.get(class_id).map(|c| &c.instance_methods);
            model_aliases(model, schema, &|name| known.is_some_and(|m| m.contains_key(name)))
        };
        for alias in aliases {
            if alias.redefined_later {
                continue;
            }
            let ty = match alias.source {
                None => continue,
                Some(AliasSource::Method(method)) => {
                    let ret = self.method_return_ty(class_id, method);
                    self.unfold_model_alias(class_id, &alias.new);
                    let target = &mut self.classes.entry(class_id.clone()).or_default().instance_methods;
                    Self::register_method_return(target, &alias.new, ret.as_ref());
                    continue;
                }
                Some(AliasSource::Synthesized { name, item }) => Some(synthesized_reader_ty(item, &name)),
                // The copy forwards to `old` on the model itself, so it
                // answers what dispatch finds for `old` there: the
                // model's own entry, or the nearest parent's (an app base
                // class that redefines `reload`), substituted as the
                // instance-method dispatch in `body::send` does: self as
                // this model, and a model ancestor's own class as this
                // model. Nothing yet when the parent's override has no
                // return so far: a later harvest has it.
                Some(AliasSource::Inherited(name)) => {
                    let model_ty = Ty::Class { id: class_id.clone(), args: vec![].into() };
                    let receiver_is_model = self.classes.get(class_id).is_some_and(|c| c.table.is_some());
                    let mut current = Some(class_id);
                    let mut found = None;
                    for _ in 0..32 {
                        let Some(cid) = current else { break };
                        let Some(cls) = self.classes.get(cid) else { break };
                        if let Some(ty) = cls.instance_methods.get(&name) {
                            let ty = ty.subst_self(&model_ty);
                            found = Some(if cid != class_id && cls.table.is_some() && receiver_is_model {
                                ty.rebind_class(cid, class_id)
                            } else {
                                ty
                            });
                            break;
                        }
                        current = cls.parent.as_ref();
                    }
                    found
                }
            };
            if let Some(ty) = ty {
                self.unfold_model_alias(class_id, &alias.new);
                self.classes.entry(class_id.clone()).or_default().instance_methods.insert(alias.new, ty);
            }
        }
    }

    /// The alias is the model's own method, which Ruby puts ahead of an
    /// included module's: drop `name` from the fold's copies, so
    /// `fold_concern_surfaces` leaves the alias's entry in place even when
    /// the fold wrote `name` on a harvest before the alias had a type.
    fn unfold_model_alias(&mut self, class_id: &ClassId, name: &Symbol) {
        if let Some((instance, _)) = self.concern_folded.get_mut(class_id) {
            instance.remove(name);
        }
    }

    fn harvest_method_returns(&mut self, app: &App, harvest_tests: bool) {
        let returns_span = crate::timings::begin("harvest: returns");
        for model in &app.models {
            self.harvest_one_model(model, &app.schema);
        }
        // Each body's return is read on its own, so the reads run in
        // parallel; the registry is written afterwards, in source order.
        let this = &*self;
        let returns = parallel::map_ref(&app.library_classes, |lc| {
            lc.methods().map(|method| {
                this.method_return_ty(&lc.name, method).map(|ret| this.widen_empty_base_list(app, lc, method, ret))
            }).collect::<Vec<_>>()
        });
        for (lc, rets) in app.library_classes.iter().zip(returns) {
            let class_id = &lc.name;
            // What a macro ran between two definitions of a name called an earlier one, so a call answers any of theirs:
            // unknown where one is.
            let earlier: Vec<_> = lc.methods().zip(&rets).filter_map(|(m, ret)| Some((m.replaced_name()?, m.receiver, ret.clone()))).collect();
            for (method, mut ret) in lc.methods().zip(rets) {
                for (_, _, other) in earlier.iter().filter(|(name, receiver, _)| *name == method.name.as_str() && *receiver == method.receiver) {
                    ret = ret.zip(other.clone()).map(|(a, b)| harvest_return::either(a, b));
                }
                let target = match method.receiver {
                    crate::dialect::MethodReceiver::Instance => {
                        &mut self.classes.entry(class_id.clone()).or_default().instance_methods
                    }
                    crate::dialect::MethodReceiver::Class => {
                        &mut self.classes.entry(class_id.clone()).or_default().class_methods
                    }
                };
                // Register method existence even when the body can't be
                // typed: these classes are now ingested (their `def`s are
                // real), so a call resolves to the inferred return or to
                // Untyped (gradual) rather than "no known method". Unlike an
                // unregistered class, this doesn't mask a typo — the method
                // has to be defined in the file to land here.
                Self::register_method_return(target, &method.name, ret.as_ref());
            }
        }
        if harvest_tests {
            for module in &app.test_modules {
                for method in &module.helpers {
                    let ret = self.method_return_ty(&module.name, method);
                    let class = self.classes.entry(module.name.clone()).or_default();
                    let table = match method.receiver {
                        crate::dialect::MethodReceiver::Instance => &mut class.instance_methods,
                        crate::dialect::MethodReceiver::Class => &mut class.class_methods,
                    };
                    Self::register_method_return(table, &method.name, ret.as_ref());
                }
            }
        }
        // Controllers: harvest each action/helper method's return type so a
        // sibling call (`@story = find_story`) resolves. Conservative like
        // library classes — only concrete (non-Var) bodies are registered;
        // an untypeable helper stays unresolved rather than masking to
        // Untyped. All controller methods are instance methods (Action has
        // no class-receiver variant).
        for controller in &app.controllers {
            let class_id = &controller.name;
            // Class-side methods register like a library class's: the
            // method exists whether or not its body can be typed, so a
            // call to it resolves to the inferred return or to Untyped
            // rather than "no known method".
            for method in controller.class_methods() {
                let ret = self.method_return_ty(class_id, method);
                let target = &mut self.classes.entry(class_id.clone()).or_default().class_methods;
                Self::register_method_return(target, &method.name, ret.as_ref());
            }
            for action in controller.actions() {
                let Some(body_ty) =
                    tuple_return_ty(&action.body).or_else(|| effective_return_ty(&action.body))
                else {
                    continue;
                };
                if matches!(body_ty, Ty::Var { .. }) {
                    continue;
                }
                let target =
                    &mut self.classes.entry(class_id.clone()).or_default().instance_methods;
                Self::insert_inferred_return(target, &action.name, body_ty);
            }
        }

        drop(returns_span);
        let block_values = crate::timings::begin("harvest: block values");
        self.harvest_block_value_methods(app);
        drop(block_values);
        let _folds = crate::timings::begin("harvest: folds");
        self.fold_concern_surfaces(app);
        self.fold_host_surfaces(app);
        self.fold_extended_modules(app);
        self.fold_current_attribute_forwarders(app);
    }

    /// Rebuild every class's `block_value_methods` from the bodies as
    /// this round typed them. Derived state, so rebuilt rather than
    /// accumulated (as `inferred_params` is, for the same reason); a
    /// method forwarding its block to a sibling that is one becomes one
    /// a round later, as its callee's verdict lands.
    fn harvest_block_value_methods(&mut self, app: &App) {
        // Verdicts read last round's registry and are written below, so
        // each model, class and controller is read in parallel and
        // collected in source order.
        // A body with no block parameter and no `yield` answers no block's
        // value (each arm `returns_block_value` accepts is a `yield`, a
        // local only a `yield` assigns, or a call handed the block
        // parameter), so only the others are asked.
        let this = &*self;
        let models = parallel::map_ref(&app.models, |model| {
            model
                .methods()
                .filter(|method| {
                    let bp = method.block_param.as_ref().map(|p| &p.name);
                    may_return_block_value(&method.body, bp)
                        && this.returns_block_value(&model.name, &method.name, &method.body, bp)
                })
                .map(|method| (model.name.clone(), method.name.clone()))
                .collect::<Vec<_>>()
        });
        let classes = parallel::map_ref(&app.library_classes, |lc| {
            lc.methods()
                .filter(|method| {
                    let bp = method.block_param.as_ref().map(|p| &p.name);
                    may_return_block_value(&method.body, bp) && this.returns_block_value(&lc.name, &method.name, &method.body, bp)
                })
                .map(|method| (lc.name.clone(), method.name.clone()))
                .collect::<Vec<_>>()
        });
        let controllers = parallel::map_ref(&app.controllers, |controller| {
            controller
                .actions()
                .filter(|action| {
                    may_return_block_value(&action.body, action.block_param.as_ref())
                        && this.returns_block_value(&controller.name, &action.name, &action.body, action.block_param.as_ref())
                })
                .map(|action| (controller.name.clone(), action.name.clone()))
                .collect::<Vec<_>>()
        });
        let mut found: Vec<(ClassId, Symbol)> = models.into_iter().chain(classes).chain(controllers).flatten().collect();
        for info in self.classes.values_mut() {
            info.block_value_methods.clear();
        }
        // Not the registered method tables: the registry lists the built-in
        // method there too (`MemoryStore#fetch`), so only the app's own
        // source can tell that the app replaced it.
        let source_methods = SourceMethodIndex::new(app);
        for (class, method) in registry::stdlib::BUILTIN_BLOCK_VALUE_METHODS {
            let class_id = ClassId(Symbol::from(*class));
            // Either side: `RestClient.get` is a class method.
            if !source_methods.instance_method(&class_id, method) && !source_methods.class_method(&class_id, method) {
                found.push((class_id, Symbol::from(*method)));
            }
        }
        for (class_id, method) in found {
            self.classes.entry(class_id).or_default().block_value_methods.insert(method);
        }
    }

    /// A `CurrentAttributes` class-level forwarder answers exactly what
    /// its instance twin answers, because `ingest::current_attributes`
    /// wrote it that way (`def self.user; Current.instance.user; end`).
    /// Copy the answer across rather than letting the forwarder's body
    /// be typed, because that body cannot type: `Ty::Class { Current }`
    /// serves as both the class object and an instance in this type
    /// system, and the class-method table is consulted first — so
    /// `Current.instance.user` looks up the FORWARDER, finds the entry
    /// it is itself in the middle of computing, and settles on
    /// `Untyped`. Every class-level read app code writes went through
    /// one of these, so campfire's whole per-request surface
    /// (`Current.user.rooms`, and every ivar downstream) was gradual
    /// while the instance side had the shapes all along.
    ///
    /// Runs at the end of each fixpoint round, after the harvest that
    /// would otherwise overwrite it, so the next round types the
    /// forwarder's callers against the real answer.
    fn fold_current_attribute_forwarders(&mut self, app: &App) {
        for id in &app.current_attribute_classes {
            let Some(cls) = self.classes.get(id) else { continue };
            // Only names that exist on BOTH sides: `instance` and
            // `reset` have no instance twin and are typed from their own
            // bodies, and a hand-written `def self.x` that the synthesis
            // skipped is not a forwarder either.
            // Not setters: the instance writer returns its body's tail
            // (campfire's `session=` ends in `self.user = …`, a User?)
            // while the forwarder `def self.session=(value);
            // Current.instance.session = value; end` returns the
            // assignment's value — the Session. Its own body types that
            // correctly; copying the instance answer over it declared
            // `-> User?` on a function spinel compiled to return the
            // Session, and the C did not link.
            let copied: Vec<(Symbol, Ty)> = cls
                .class_methods
                .keys()
                .filter(|name| !is_setter_name(name))
                .filter_map(|name| {
                    cls.instance_methods.get(name).map(|ty| (name.clone(), ty.clone()))
                })
                .collect();
            let Some(cls) = self.classes.get_mut(id) else { continue };
            for (name, ty) in copied {
                cls.class_methods.insert(name, ty);
            }
        }
    }

    /// Concern fold: `include SomeConcern` makes the module's instance
    /// methods — and, via ActiveSupport::Concern's `class_methods do`,
    /// its class-side defs — callable on the includer
    /// (`Account.find_local!`). Copy both surfaces onto each includer,
    /// chasing module→module includes transitively. Runs at the end of
    /// every harvest so each fixpoint round's refinement of the module's
    /// returns propagates; `concern_folded` remembers which keys the
    /// fold wrote so refinements overwrite prior *copies* but never the
    /// includer's own or catalog entries. Folding into the registry
    /// (rather than chasing includes at dispatch time) means every
    /// consumer — dispatch, `ide::members_of`, completion — sees the
    /// mixed-in surface identically.

    /// `extend Mod` in a class body: Mod's INSTANCE methods become the
    /// class's singleton methods (`extend TrackCurrent` gives `User.current`,
    /// `User.with_current`). Folded the way an `include`d module's surface
    /// is, onto the class-side table, with the class's own methods winning.
    /// `extend self` is the module-function idiom, handled at ingest.
    fn fold_extended_modules(&mut self, app: &App) {
        let mut wanted: Vec<(ClassId, Vec<(ClassId, bool)>)> = Vec::new();
        let extends_of = |exprs: &mut dyn Iterator<Item = &Expr>| {
            let mut out: Vec<(ClassId, bool)> = Vec::new();
            for expr in exprs {
                let (prepended, args) = match (&*expr.node, crate::ingest::singleton_mixins::mixed_in(expr)) {
                    (ExprNode::Send { recv: None, method, args, .. }, _) if method.as_str() == "extend" => (false, args.as_slice()),
                    (_, Some((true, modules))) if expr.decisions & crate::expr::BODY_STATEMENT != 0 => (true, modules),
                    _ => continue,
                };
                // Not in the written order: `prepend A, B` puts A ahead, and the fold's last module wins.
                let args: Vec<&Expr> = if prepended { args.iter().rev().collect() } else { args.iter().collect() };
                for arg in args {
                    let ExprNode::Const { path } = &*arg.node else { continue };
                    // Rubydex resolved the written name in its real
                    // nesting; one it has no answer for names no source
                    // module, so it is read as written.
                    let id = self.const_resolver.namespace(arg.span, path).cloned()
                        .unwrap_or_else(|| mixin_path_id(path));
                    let resolved = self.classes.contains_key(&id).then_some(id);
                    if let Some(id) = resolved {
                        out.push((id, prepended));
                    }
                }
            }
            // Not an `extend` written after a `prepend`: the prepended module still comes ahead.
            out.sort_by_key(|(_, prepended)| *prepended);
            out
        };
        for model in &app.models {
            let mut items = model.body.iter().filter_map(|item| match item {
                ModelBodyItem::Unknown { expr, .. } => Some(expr),
                _ => None,
            });
            let ext = extends_of(&mut items);
            if !ext.is_empty() {
                wanted.push((model.name.clone(), ext));
            }
        }
        for lc in &app.library_classes {
            let ext = extends_of(&mut lc.calls());
            if !ext.is_empty() {
                wanted.push((lc.name.clone(), ext));
            }
        }
        let module_ids: crate::det::HashSet<&ClassId> =
            app.library_classes.iter().filter(|lc| lc.is_module).map(|lc| &lc.name).collect();
        for (id, modules) in wanted {
            // The concern fold already includes nested methods with Ruby's
            // precedence. Walking those modules again would overwrite overrides.
            for (m, prepended) in modules {
                if !module_ids.contains(&m) {
                    continue;
                }
                let Some(module) = self.classes.get(&m) else { continue };
                let inst = module.instance_methods.clone();
                // Its own and those of the modules it includes, not the catalog's entries `inst` may also hold.
                let mut defined = crate::det::HashSet::default();
                let mut pending = vec![&m];
                let mut seen = crate::det::HashSet::default();
                while let Some(id) = pending.pop() {
                    if seen.insert(id) && let Some(module) = self.classes.get(id) {
                        defined.extend(module.source_instance_methods.iter().cloned());
                        pending.extend(&module.includes);
                    }
                }
                let folded = self.concern_folded.entry(id.clone()).or_default();
                let cls = self.classes.entry(id.clone()).or_default();
                for (name, ty) in inst {
                    // Not over an entry but the catalog's and the gem's `import`, which are `ActiveRecord::Base`'s: an
                    // extension is nearer.
                    let base_seed = !cls.source_class_methods.contains(&name)
                        && cls.class_methods.get(&name).is_some_and(|ty| {
                            crate::lower::activerecord_import::is_seed(&name, ty)
                                || defined.contains(&name) && is_class_catalog_seed(&id, &name, ty)
                        });
                    if !prepended && cls.class_methods.contains_key(&name) && !folded.1.contains(&name) && !base_seed {
                        continue;
                    }
                    cls.class_methods.insert(name.clone(), ty);
                    folded.1.insert(name);
                }
            }
        }
    }

    fn fold_concern_surfaces(&mut self, app: &App) {
        type Surface = (HashMap<Symbol, Ty>, HashMap<Symbol, Ty>, Vec<ClassId>);
        // The AR instance names the catalog seeds with a return, and each
        // class name's declarations (asked only for those names).
        let ar_instance: crate::det::HashSet<&str> = crate::catalog::AR_CATALOG
            .iter()
            .filter(|e| e.receiver == crate::catalog::ReceiverContext::Instance && e.return_kind.is_some())
            .map(|e| e.name)
            .collect();
        let declarations: std::cell::OnceCell<HashMap<&ClassId, Vec<&crate::dialect::LibraryClass>>> =
            std::cell::OnceCell::new();
        let declared_instance_method = |class: &ClassId, name: &Symbol| {
            declarations
                .get_or_init(|| {
                    let mut by_name: HashMap<&ClassId, Vec<&crate::dialect::LibraryClass>> = HashMap::default();
                    for lc in &app.library_classes {
                        by_name.entry(&lc.name).or_default().push(lc);
                    }
                    by_name
                })
                .get(class)
                .is_some_and(|all| {
                    all.iter().any(|other| {
                        other.methods().any(|d| &d.name == name && d.receiver == crate::dialect::MethodReceiver::Instance)
                    })
                })
        };
        let module_surfaces: HashMap<ClassId, Surface> = app
            .library_classes
            .iter()
            .filter(|lc| lc.is_module)
            .filter_map(|lc| {
                let cls = self.classes.get(&lc.name)?;
                // What the host fold lent the module is the includers'
                // own surface; copying it back down would only hand an
                // includer a stale answer about itself.
                let mut inst = cls.instance_methods.clone();
                if let Some(lent) = self.host_folded.get(&lc.name) {
                    inst.retain(|name, _| !lent.contains(name));
                }
                // The AR instance catalog seeded onto a model concern
                // (`registry::library`) types the concern's own bare calls;
                // it is not a definition, so it must not claim the name on
                // the includer ahead of a module that defines it.
                inst.retain(|name, _| !ar_instance.contains(name.as_str()) || declared_instance_method(&lc.name, name));
                // A sidecar signature for the module's `def self.name`
                // is filed under instance_methods (see the sidecar loop)
                // but is the singleton's, not the includers' instance.
                inst.retain(|name, _| {
                    !(cls.sidecar_only_instance_methods.contains(name)
                        && cls.source_class_methods.contains(name)
                        && !cls.source_instance_methods.contains(name))
                });
                Some((lc.name.clone(), (inst, cls.class_methods.clone(), cls.includes.clone())))
            })
            .collect();
        if module_surfaces.is_empty() {
            return;
        }

        let targets: Vec<(ClassId, Vec<ClassId>)> = self
            .classes
            .iter()
            .filter(|(_, c)| !c.includes.is_empty())
            .map(|(id, c)| (id.clone(), c.includes.clone()))
            .collect();
        for (id, includes) in targets {
            // Not breadth-first over the closure: Ruby looks a method up in the last-included module first, and in a module before the modules it includes.
            fn ancestors(m: &ClassId, surfaces: &HashMap<ClassId, Surface>, seen: &mut HashSet<ClassId>, out: &mut Vec<ClassId>) {
                if !seen.insert(m.clone()) {
                    return;
                }
                out.push(m.clone());
                if let Some((_, _, nested)) = surfaces.get(m) {
                    for n in nested.iter().rev() {
                        ancestors(n, surfaces, seen, out);
                    }
                }
            }
            let mut queue = Vec::new();
            let mut seen: HashSet<ClassId> = HashSet::default();
            for m in includes.iter().rev() {
                ancestors(m, &module_surfaces, &mut seen, &mut queue);
            }
            let mut taken_inst: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
            let mut taken_class: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
            for m in &queue {
                let Some((inst, class_side, _)) = module_surfaces.get(m) else {
                    continue;
                };
                let folded = self.concern_folded.entry(id.clone()).or_default();
                let cls = self.classes.entry(id.clone()).or_default();
                for (name, ty) in inst {
                    if cls.instance_methods.contains_key(name) && !folded.0.contains(name) {
                        continue; // own/catalog entry wins
                    }
                    if !taken_inst.insert(name.clone()) {
                        continue;
                    }
                    cls.instance_methods.insert(name.clone(), ty.clone());
                    folded.0.insert(name.clone());
                }
                for (name, ty) in class_side {
                    if cls.class_methods.contains_key(name) && !folded.1.contains(name) {
                        continue;
                    }
                    if !taken_class.insert(name.clone()) {
                        continue;
                    }
                    cls.class_methods.insert(name.clone(), ty.clone());
                    folded.1.insert(name.clone());
                }
            }
        }
    }

    /// Host fold: the other direction of `fold_concern_surfaces`. A
    /// concern's methods run on its includer, so a bare call in one
    /// (`resume_session` in `Impersonation`) may name a method the
    /// module never defines — the includer does, or a sibling concern
    /// the includer also mixes in. With ONE includer the module's
    /// bodies are typed with that class as `self` and the call resolves
    /// there. With several, `self` stays the module (a union `self` is
    /// a poly cliff on every send) and the call fell to `untyped`,
    /// which then spread: Rails' authentication concern split across
    /// two modules left `current_user` as `User | untyped` in every
    /// controller that read it.
    ///
    /// So lend the module the answer when there is exactly one: a name
    /// the module's bodies call on implicit `self`, that the module
    /// does not define, and that EVERY includer resolves to the same
    /// type. Includers that disagree, or one that lacks the method,
    /// leave the call as it was, except that answers which are each a
    /// class object lend their union, which a Module query reads. Runs
    /// after the concern fold, so an includer's surface already carries
    /// its other concerns' methods.
    fn fold_host_surfaces(&mut self, app: &App) {
        let modules: BTreeSet<&ClassId> =
            app.library_classes.iter().filter(|lc| lc.is_module).map(|lc| &lc.name).collect();
        if modules.is_empty() {
            return;
        }
        // Module → the non-module classes that include it, transitively.
        let mut hosts: HashMap<ClassId, BTreeSet<ClassId>> = HashMap::default();
        for (id, cls) in &self.classes {
            if modules.contains(id) || cls.includes.is_empty() {
                continue;
            }
            let mut queue = cls.includes.clone();
            let mut seen: BTreeSet<ClassId> = queue.iter().cloned().collect();
            let mut qi = 0;
            while qi < queue.len() {
                let m = queue[qi].clone();
                qi += 1;
                if modules.contains(&m) {
                    hosts.entry(m.clone()).or_default().insert(id.clone());
                }
                for n in self.classes.get(&m).map(|c| c.includes.as_slice()).unwrap_or_default() {
                    if seen.insert(n.clone()) {
                        queue.push(n.clone());
                    }
                }
            }
        }

        fn bare_calls(e: &Expr, out: &mut BTreeSet<Symbol>) {
            if let ExprNode::Send { recv: None, method, .. } = &*e.node {
                out.insert(method.clone());
            }
            e.node.for_each_child(&mut |c| bare_calls(c, out));
        }

        for lc in app.library_classes.iter().filter(|lc| lc.is_module) {
            let lent_before = self.host_folded.remove(&lc.name).unwrap_or_default();
            let mut lent = BTreeSet::new();
            let mut agreed: Vec<(Symbol, Ty)> = Vec::new();
            // A sole includer is `self` in the module's bodies already.
            if let Some(hosts) = hosts.get(&lc.name).filter(|h| h.len() > 1) {
                let mut called = BTreeSet::new();
                for method in lc.methods() {
                    bare_calls(&method.body, &mut called);
                }
                let own = self.classes.get(&lc.name);
                for name in called {
                    if own.is_some_and(|c| c.instance_methods.contains_key(&name))
                        && !lent_before.contains(&name)
                    {
                        continue; // the module's own answer
                    }
                    // Not the includer's own table alone: a method its superclass defines answers it too (a mailer's
                    // `message`, ActionMailer::Base's).
                    let answers: Vec<_> = hosts.iter().map(|h| {
                        let mut at = Some(h);
                        for _ in 0..32 {
                            let Some(cls) = at.and_then(|id| self.classes.get(id)) else { return None };
                            if let Some(ty) = cls.instance_methods.get(&name) {
                                return Some(ty);
                            }
                            // Not the parent's: an override whose return nothing resolved answers nothing yet.
                            if cls.source_instance_methods.contains(&name) {
                                return None;
                            }
                            at = cls.parent.as_ref();
                        }
                        None
                    }).collect();
                    let Some(Some(first)) = answers.first() else { continue };
                    if first.is_unknown() {
                        continue;
                    }
                    // Not a `self`-typed answer: dispatch from the module would read `self` as the module.
                    if answers.iter().flatten().any(|a| a.subst_self(&Ty::Bottom) != **a) {
                        continue;
                    }
                    if answers.iter().all(|a| *a == Some(*first)) {
                        agreed.push((name, (*first).clone()));
                    } else if let Some(classes) = class_object_union(&answers) {
                        // Each includer answers its own class (a hook such as
                        // `def shape = Circle`): the call is one of those
                        // class objects, which a Module query reads.
                        agreed.push((name, classes));
                    }
                }
            }
            let cls = self.classes.entry(lc.name.clone()).or_default();
            for name in &lent_before {
                cls.instance_methods.remove(name);
            }
            for (name, ty) in agreed {
                cls.instance_methods.insert(name.clone(), ty);
                lent.insert(name);
            }
            if !lent.is_empty() {
                self.host_folded.insert(lc.name.clone(), lent);
            }
        }
    }

    /// Conservative insertion: don't overwrite a `Ty::Fn` (RBS-sourced
    /// signature whose return is what dispatch already returns). Don't
    /// overwrite a more-concrete type with `Ty::Var`. Otherwise replace
    /// or insert. This is the join rule that keeps RBS-declared
    /// signatures authoritative while letting inference fill the rest.
    /// Register a model method's return type. A resolved body type is
    /// authoritative. When the body couldn't be typed (`Var`/`None`) after
    /// analysis, register the method's *existence* as `Untyped` (a gradual
    /// escape) so calls to it resolve — turning a dispatch error into a
    /// gradual warning rather than a hard "no known method". A real type
    /// found by any pass is never clobbered by the fallback.
    /// What `method`'s body returns — its tail. A setter is no
    /// exception: `def session=(value)` RETURNS its tail (campfire's
    /// ends in `self.user = session.user`, a User?) even though the
    /// call `x.session = v` EVALUATES to `v`; the body typer answers
    /// the call-site fact, the harvest the function's, and a compiled
    /// target (spinel) returns what the function returns.
    /// A base's `def filters = []` that subclasses override answers, under Ruby's dispatch, one of their Arrays.
    fn widen_empty_base_list(&self, app: &App, lc: &crate::dialect::LibraryClass, method: &crate::dialect::MethodDef, ret: Ty) -> Ty {
        let empty = |e: &crate::expr::Expr| matches!(&*e.node, ExprNode::Array { elements, .. } if elements.is_empty());
        let last = match &*method.body.node {
            ExprNode::Seq { exprs } => exprs.last(),
            _ => Some(&method.body),
        };
        if lc.is_module
            || method.receiver != crate::dialect::MethodReceiver::Instance
            || !last.is_some_and(empty)
            || !matches!(&ret, Ty::Array { elem } if elem.is_unknown())
        {
            return ret;
        }
        let descends = |start: Option<&ClassId>| {
            let mut at = start.cloned();
            for _ in 0..32 {
                match at {
                    Some(id) if id == lc.name => return true,
                    Some(id) => at = self.classes.get(&id).and_then(|c| c.parent.clone()),
                    None => return false,
                }
            }
            false
        };
        let mut elems = Vec::new();
        for sub in app.library_classes.iter().filter(|c| !c.is_module && descends(c.parent.as_ref())) {
            if !sub.methods().any(|m| m.name == method.name && m.receiver == method.receiver) {
                continue;
            }
            match self.classes.get(&sub.name).and_then(|c| c.instance_methods.get(&method.name)) {
                Some(Ty::Array { elem }) if !elem.is_unknown() => elems.push((**elem).clone()),
                Some(Ty::Tuple { elems: slots }) if !slots.is_empty() && slots.iter().all(|t| !t.is_unknown()) => {
                    elems.extend(slots.iter().cloned());
                }
                _ => return ret,
            }
        }
        match elems.into_iter().reduce(body::union_of) {
            Some(elem) => Ty::Array { elem: std::sync::Arc::new(elem) },
            None => ret,
        }
    }

    fn method_return_ty(&self, _class_id: &ClassId, method: &crate::dialect::MethodDef) -> Option<Ty> {
        // A declared signature (ingest-expanded DSL, RBS, …) wins over
        // body harvest: `delegated_type`'s `def page; leafable if page?;
        // end` body types as the full polymorphic union, but the useful
        // call-site answer is `Page | nil`.
        if let Some(Ty::Fn(fn_ty)) = &method.signature {
            return Some((*fn_ty.ret).clone());
        }
        tuple_return_ty(&method.body)
            .or_else(|| effective_return_ty_with(&method.body, Self::class_object_return_ty))
    }

    /// A return value that is a class constant is the CLASS, not an
    /// instance of it: lobsters' `Search#searched_model` is
    /// `what == :stories ? Story : Comment`. The body typer gives a class
    /// constant the same `Ty::Class { C }` an instance has (deliberately,
    /// so `Story.where` dispatches), and harvesting that as the return
    /// declared `-> (Comment | Story)` in the emitted RBS, a lie spinel
    /// trusted, which hid a `searched_model.none` NoMethodError (#132).
    /// The boundary is drawn here, the way `Relation` is: `Class[C]`, which
    /// RBS spells `singleton(C)` and `dispatch` reads back as `C`.
    ///
    /// Each return alternative is promoted on its own, so a method that
    /// returns `C` on one path and `C.new` on another declares
    /// `singleton(C) | C`. Nominal types alone don't tell `C` from
    /// `C.new`; the body typer's identity evidence does, including a local
    /// copy of `C`. An unresolved alternative keeps the whole return unknown.
    fn class_object_return_ty(body: &Expr) -> Option<Ty> {
        Self::class_object_value_ty(body, true)
    }

    /// Values stored by an expression exclude returns from the enclosing method.
    fn class_object_expr_ty(body: &Expr) -> Option<Ty> {
        Self::class_object_value_ty(body, false)
    }

    fn class_object_value_ty(body: &Expr, include_returns: bool) -> Option<Ty> {
        let mut promoted = false;
        let mut tys = Vec::new();
        for leaf in value_leaves(body, include_returns) {
            let ty = leaf.ty.clone().unwrap_or_else(crate::analyze::body::unknown);
            // A runtime-created class has kind Class/Module but no named identity.
            let value = if let ExprNode::BoolOp { left, op, right, surface } = &*leaf.node {
                body::class_object_boolop_ty(left, *op, *surface, right)?
            } else if matches!(&ty, Ty::Class { id, .. } if matches!(id.0.as_str(), "Class" | "Module"))
                && !matches!(&*leaf.node, ExprNode::Const { .. })
            { ty.clone() } else { class_object_arg_ty(leaf, ty.clone()) };
            promoted |= value != ty;
            tys.push(value);
        }
        if !promoted {
            return body.ty.clone();
        }
        // An unresolved alternative must not disappear behind a proven one.
        if tys.iter().any(Ty::has_unknown_arm) {
            return Some(crate::analyze::body::unknown());
        }
        Some(crate::analyze::body::union_many(tys))
    }

    /// True when every value `body` can return is the value of the
    /// block the method was called with: `yield`, or a call handing
    /// `block_param` on to a method that itself returns its block's
    /// value (see `ClassInfo::block_value_methods`). A raising arm
    /// returns nothing and does not count against it; a `return` off
    /// the tail must pass the same test, or the walk declines.
    fn returns_block_value(
        &self,
        owner: &ClassId,
        method: &Symbol,
        body: &Expr,
        block_param: Option<&Symbol>,
    ) -> bool {
        let leaves = return_leaves(body);
        // Only campfire's explicit `RecordCache#fetch` contract answers
        // its block's value, a local that only ever holds it, or — on a
        // hit — the records a snapshot of that value rebuilds:
        // `….map { |name, attrs| name.constantize.instantiate(attrs) }`
        // (analysis sees the source; `lower::record_snapshot` later makes
        // it `ActiveRecord::Base.instantiate_named`, accepted too). The rebuild is typed as the
        // block's value on the claim that the snapshot under a key was
        // taken from what this block returned for that key: the same
        // records, in order, of the same classes. That is the contract the
        // cache relies on in Rails too; a snapshot of anything else would
        // be the app's bug under either runtime. This is a domain contract,
        // not a fact recoverable from arbitrary serialized data: callers
        // must not reuse a key for a different result shape. The
        // cache-through contract test exercises miss/hit reconstruction,
        // ordering, and distinct Article/Comment keys.
        let yield_locals = yield_only_locals(body);
        let record_cache_fetch = method.as_str() == "fetch"
            && matches!(owner.0.as_str(), "RecordCache" | "Campfire::RecordCache");
        let rebuild = |leaf: &Expr| {
            record_cache_fetch &&
            matches!(&*leaf.node, ExprNode::Send { method, block: Some(b), .. }
                if method.as_str() == "map"
                    && matches!(&*b.node, ExprNode::Lambda { body, .. }
                        if return_leaves(body).iter().all(|l| snapshot_rebuild(l))))
        };
        // The rebuild is only ever the block's value AGAIN: some path must
        // answer the block's value itself.
        let direct = leaves.iter().any(|leaf| match &*leaf.node {
            ExprNode::Yield { .. } => true,
            ExprNode::Var { name, .. } => yield_locals.contains(name),
            _ => false,
        });
        !leaves.is_empty()
            && leaves.iter().all(|leaf| match &*leaf.node {
                ExprNode::Yield { .. } => true,
                ExprNode::Var { name, .. } => yield_locals.contains(name),
                _ if direct && rebuild(leaf) => true,
                ExprNode::Send { recv, method, block: Some(b), .. } => {
                    let forwards = matches!(
                        (&*b.node, block_param),
                        (ExprNode::Var { name, .. }, Some(bp)) if name == bp
                    );
                    // The callee's own verdict, asked through the same
                    // dispatch rule a call site uses, with a stand-in
                    // informative block type.
                    let recv_ty = match recv {
                        Some(r) => r.ty.clone(),
                        None => Some(Ty::Class { id: owner.clone(), args: vec![].into() }),
                    };
                    // `Rails.cache` by its spelling too: app analysis
                    // does not type it (the runtime's RBS is not in the
                    // app registry), and `fetch` on the framework's
                    // store answers the block's value, fresh or cached.
                    let rails_cache = method.as_str() == "fetch"
                        && recv.as_ref().is_some_and(|r| crate::lower::rails_cache::is_rails_cache(r));
                    forwards
                        && (rails_cache
                            || crate::analyze::body::BodyTyper::new(&self.classes)
                                .block_value_return(recv_ty.as_ref(), method, Some(&Ty::Nil))
                                .is_some())
                }
                _ => false,
            })
    }

    fn register_method_return(
        table: &mut HashMap<Symbol, Ty>,
        method: &Symbol,
        body_ty: Option<&Ty>,
    ) {
        match body_ty {
            Some(t) if !matches!(t, Ty::Var { .. }) => {
                Self::insert_inferred_return(table, method, t.clone());
            }
            _ => {
                if !matches!(table.get(method), Some(t) if !matches!(t, Ty::Var { .. })) {
                    table.insert(method.clone(), Ty::Untyped);
                }
            }
        }
    }

    fn insert_inferred_return(
        table: &mut HashMap<Symbol, Ty>,
        method: &Symbol,
        ty: Ty,
    ) {
        harvest_return::insert_inferred_return(table, method, ty);
    }

    /// Walk every Send across the app, look up each call's target
    /// method, and unify the argument types into
    /// `self.inferred_params` for that (class, method). Mirrors
    /// Spinel's `detect_poly_params` (`spinel_codegen.rb:6928-7052`)
    /// at a higher level — we work with structured `Ty` values rather
    /// than string fingerprints, so unification is direct: same type →
    /// keep; nil + T → T?; otherwise → union widen.
    fn unify_params_from_call_sites(&mut self, app: &App, scope: UnifyScope) {
        // Rebuilt from scratch every fixpoint round. The table is pure
        // derived state — a function of the types the last typing pass
        // wrote onto the call-site argument expressions — and carrying
        // it forward makes it MONOTONIC in the wrong direction: round 1
        // sees `self.id = generate_id` before `generate_id` is known
        // and records `Untyped`; round 2 sees `Str`; unify fuses them
        // into `Str | Untyped`, which is `untyped` with extra steps.
        // The refined round strictly dominates the one before it, so
        // the earlier observation has nothing to contribute.
        self.sidecar_slots.wanted = app.pins_unresolved_params;
        // The round before's rows: a guess may widen a concern's slot, which only the fold below types from its includers.
        let prev_rows = std::mem::take(&mut self.inferred_params);
        let helpers = &app.helper_method_index;
        // A CALLEE'S KEYWORD PARAMETER IS NOT ITS KWARGS HASH. The
        // fourth slot carries a call's trailing `kwargs: true` entries
        // by NAME so they can be placed on the keyword params they
        // actually bind to; without it the whole hash lands in the
        // position the hash occupies, and a `def f(room,
        // involvement:)` called as `f(room, involvement: str)` is
        // declared `involvement: Hash[Symbol, String?]` — a second
        // description of the argument list that disagrees with the
        // `def`. campfire's `next_involvement_for` emitted exactly
        // that, and spinel gave the param an `sp_SymPolyHash *`.
        struct Work<'a> {
            owner: Option<&'a ClassId>, roots: Vec<(&'a Expr, bool)>, params: Vec<Symbol>, caller: Option<&'a Symbol>,
        }
        impl<'a> Work<'a> {
            // A sibling may have its only caller in a positional or keyword
            // default. Keep these sends on the same side of self as the body,
            // including their dependencies for incremental retyping.
            fn method(owner: &'a ClassId, method: &'a crate::dialect::MethodDef) -> Self {
                let class_body = method.receiver == MethodReceiver::Class;
                let roots = method.params.iter().filter_map(|p| p.default.as_ref())
                    .chain(std::iter::once(&method.body)).map(|expr| (expr, class_body)).collect();
                let params = method.params.iter().map(|p| p.name.clone()).collect();
                Self { owner: Some(owner), roots, params, caller: Some(&method.name) }
            }
        }
        let mut work = Vec::new();
        let tables = self.unify_memo.tables(|| (Self::param_shapes(app), Self::defined_methods(app)));
        let (params_by_method, defined) = (&tables.0, &tables.1);
        // Class-level reverse call graph, rebuilt alongside the param
        // table off the same walk — each `collect_send_sites` call
        // already knows the class it is walking, so the edges are the
        // slice of sites it appended. See `called_targets`.
        self.callers_by_target.clear();
        for model in &app.models {
            for method in model.methods() {
                work.push(Work::method(&model.name, method));
            }
            for scope_item in model.scopes() {
                let roots = vec![(&scope_item.body, true)];
                work.push(Work { owner: Some(&model.name), roots, params: Vec::new(), caller: None });
            }
            // A block-form lifecycle hook (`after_create_commit -> {
            // room.receive(self) }`) is a method body that only becomes
            // a method at lowering, so its calls were never sites: the
            // callee's parameters stayed untyped. campfire's
            // `Room#receive(message)` was, and through it the message
            // `Room::PushMessageJob` is enqueued with.
            for item in model.body.iter() {
                let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                if let Some(body) = block_callback_body(expr) {
                    let roots = vec![(body, false)];
                    work.push(Work { owner: Some(&model.name), roots, params: Vec::new(), caller: None });
                    continue;
                }
                // A class-body call of the model's own class method
                // (`custom_strategy :title, with: proc { … }`) is the call
                // site that types it, as a controller's macro call is.
                let ExprNode::Send { recv, method, .. } = &*expr.node else { continue };
                if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && model.methods().any(|m| m.receiver == MethodReceiver::Class && m.name == *method)
                {
                    let roots = vec![(expr, true)];
                    work.push(Work { owner: Some(&model.name), roots, params: Vec::new(), caller: None });
                }
            }
        }
        for lc in &app.library_classes {
            for method in lc.methods() {
                work.push(Work::method(&lc.name, method));
            }
            // What the emitted body runs as it loads, `register(new("HS256", OpenSSL::Digest::SHA256))` beside a `new` a method makes.
            for expr in lc.calls().filter(|e| e.decisions & crate::expr::RUNS_IN_CLASS_BODY != 0) {
                work.push(Work { owner: Some(&lc.name), roots: vec![(expr, true)], params: Vec::new(), caller: None });
            }
        }
        for controller in &app.controllers {
            for action in controller.actions() {
                let mut roots = Vec::new();
                let defaults = action.opt_params.iter().map(|(_, d)| d).chain(action.kw_params.iter().filter_map(|(_, d)| d.as_ref()));
                for body in defaults.chain(std::iter::once(&action.body)) {
                    roots.push((body, false));
                }
                let params = action.params.fields.iter().map(|(n, _)| n.clone()).chain(action.opt_params.iter().map(|(n, _)| n.clone())).chain(action.kw_params.iter().map(|(n, _)| n.clone())).collect();
                work.push(Work { owner: Some(&controller.name), roots, params, caller: Some(&action.name) });
            }
            for method in controller.class_methods() {
                work.push(Work::method(&controller.name, method));
            }
            // A class-body macro call (`preload_site_configs %w[a], only:
            // :show`) is the call site that types the class method.
            for item in &controller.body {
                if let crate::dialect::ControllerBodyItem::ClassIvarInit { expr, .. } = item {
                    let roots = vec![(expr, true)];
                    work.push(Work { owner: Some(&controller.name), roots, params: Vec::new(), caller: None });
                }
            }
        }
        // WithViews: param sites only — no `called_targets` (no ClassId).
        if matches!(scope, UnifyScope::WithViews) {
            for view in &app.views {
                work.push(Work { owner: None, roots: vec![(&view.body, false)], params: Vec::new(), caller: None });
            }
            if let Some(seeds) = &app.seeds {
                work.push(Work { owner: None, roots: vec![(seeds, false)], params: Vec::new(), caller: None });
            }
        }
        for stmt in &app.boot_program {
            work.push(Work { owner: None, roots: vec![(stmt, false)], params: Vec::new(), caller: None });
        }

        // Class-owned items come first and are the same list in every
        // scope, so the cache lines up with them by position. Each one a
        // typing pass rewrote since the last unification is walked again;
        // the rest give the sites they gave then. Items with no owning
        // class (views, seeds, the boot program) are always walked.
        let owned = work.iter().take_while(|item| item.owner.is_some()).count();
        let retyped = self.retyped_since_unify.take();
        let reusable = |i: usize, owner: Option<&ClassId>| {
            i < owned
                && self.site_cache.len() == owned
                && retyped.as_ref().is_some_and(|r| owner.is_some_and(|o| !r.contains(o)))
        };
        let stale: Vec<usize> = (0..work.len()).filter(|&i| !reusable(i, work[i].owner)).collect();
        let collect = |item: &Work<'_>| {
            let mut sites = Vec::new();
            for (root, class_body) in &item.roots {
                self.collect_send_sites(root, item.owner, *class_body, helpers, &item.params, item.caller, &mut sites);
            }
            let targets = item.owner.map(|owner| called_targets(owner, &sites)).unwrap_or_default();
            OwnedSites { sites, targets }
        };
        let fresh: Vec<OwnedSites> = if crate::par::workers_for(stale.len()) == 1 {
            stale.iter().map(|&i| collect(&work[i])).collect()
        } else {
            crate::par::map(&stale, |&i| collect(&work[i]))
        };
        #[cfg(debug_assertions)]
        let walked: Vec<Vec<SendSite>> = work[..owned].iter().map(|item| collect(item).sites).collect();
        let mut cache = std::mem::take(&mut self.site_cache);
        cache.resize_with(owned, OwnedSites::default);
        let mut unowned: Vec<OwnedSites> = Vec::new();
        for (i, collected) in stale.into_iter().zip(fresh) {
            if i < owned { cache[i] = collected } else { unowned.push(collected) }
        }
        // A kept entry has to say what walking its body says now. One that
        // does not means something rewrote the body without recording it.
        #[cfg(debug_assertions)]
        for ((item, entry), walked) in work.iter().zip(&cache).zip(&walked) {
            assert_eq!(walked, &entry.sites, "kept send sites of {:?} are stale", item.owner);
        }
        for (item, entry) in work.iter().zip(&cache) {
            let owner = item.owner.expect("class-owned items come first");
            for target in &entry.targets {
                self.callers_by_target.entry(target.clone()).or_default().insert(owner.clone());
            }
        }
        // Read in place: most sites reach no `def` of the app, so cloning
        // every site to hand the list over cost more than reading it.
        let unknown = unknown_receiver();
        let total = cache.iter().chain(&unowned).map(|o| o.sites.len()).sum();
        let mut direct: Vec<&SendSite> = Vec::with_capacity(total);
        let mut unknown_sites: Vec<&SendSite> = Vec::new();
        for site in cache.iter().chain(&unowned).flat_map(|o| &o.sites) {
            if site.0 == unknown { unknown_sites.push(site) } else { direct.push(site) }
        }
        let guesses = GuessedSites::of(&unknown_sites, app);
        let mut open = OpenSlots::default();
        let mut observations = self.param_observations(&direct, params_by_method, defined, &mut open);
        // Not a row of its own: the site may be another class's method of the name, so it only widens a parameter some typed site reaches.
        // Not each position past a `*rest`: they all fill the one slot, so a typed `f("a")` reaches what a guessed `f("a", :b)` passes second.
        let slot = |key: &ParamKey, i: usize| {
            let rest = params_by_method.get(key).and_then(|shape| shape.slots.iter().position(|(_, kind)| matches!(kind, ParamKind::Rest)));
            rest.filter(|r| i >= *r).unwrap_or(i)
        };
        let mut guessed_open = OpenSlots::default();
        let guessed = self.call_observations(&guesses.calls(), params_by_method, defined, &mut guessed_open);
        let extra: Vec<(ParamKey, Vec<Ty>)> = {
            let typed: BTreeSet<(&ParamKey, usize)> = observations
                .iter()
                .map(|(key, tys)| (key, tys.as_slice()))
                .chain(prev_rows.iter().map(|(key, row)| (key, row.as_slice())))
                .flat_map(|(key, tys)| tys.iter().enumerate().filter(|(_, t)| !t.is_unknown()).map(move |(i, _)| (key, slot(key, i))))
                .collect();
            let reached = |(key, i): &(ParamKey, usize)| typed.contains(&(key, slot(key, *i)));
            open.slots.extend(guessed_open.slots.into_iter().filter(|at| reached(at)));
            open.forwards.extend(guessed_open.forwards.into_iter().filter(|(_, to)| reached(to)));
            open.forwards.extend(guesses.forwards);
            open.sidecar.slots.extend(guessed_open.sidecar.slots.into_iter().filter(|at| reached(at)));
            open.sidecar.elements.extend(guessed_open.sidecar.elements.into_iter().filter(|at| reached(at)));
            // A guessed observation that repeats one already kept is
            // dropped: the fold joins them, and a join is idempotent. Most
            // are the same few calls with every slot masked, once per class.
            let mut extra: Vec<(ParamKey, Vec<Ty>)> = Vec::new();
            let mut kept: HashMap<u64, Vec<usize>> = HashMap::default();
            for (key, tys) in guessed {
                let tys: Vec<Ty> = tys
                    .into_iter()
                    .enumerate()
                    .map(|(i, t)| if typed.contains(&(&key, slot(&key, i))) { t } else { Ty::Var { var: NO_EVIDENCE } })
                    .collect();
                let fingerprint = {
                    use std::hash::{Hash, Hasher};
                    let mut h = rustc_hash::FxHasher::default();
                    key.hash(&mut h);
                    tys.iter().for_each(|t| t.eq_fingerprint().hash(&mut h));
                    h.finish()
                };
                let bucket = kept.entry(fingerprint).or_default();
                if bucket.iter().any(|&i| extra[i].0 == key && extra[i].1 == tys) {
                    continue;
                }
                bucket.push(extra.len());
                extra.push((key, tys));
            }
            extra
        };
        observations.reserve(extra.len());
        observations.extend(extra);
        self.site_cache = cache;
        self.retyped_since_unify = Some(crate::det::HashSet::default());
        if !app.pins_unresolved_params {
            open.forwards.clear();
        }
        open.follow_forwards();
        self.open_param_slots = std::mem::take(&mut open.slots);
        self.sidecar_slots = SidecarSlots { wanted: self.sidecar_slots.wanted, ..std::mem::take(&mut open.sidecar) };
        let mut rows = std::mem::take(&mut self.inferred_params);
        self.unify_memo.fold(scope, &mut rows, observations);
        self.inferred_params = rows;
        // Production signatures keep their production callers' shape.
        // Fold before adding test-owned observations: a same-named test
        // helper must not feed an included production concern either.
        self.fold_concern_param_sites(app);
        // Not followed once before the fold: a concern's own slots open only in it.
        loop {
            open.slots = std::mem::take(&mut self.open_param_slots);
            let followed = open.follow_forwards();
            self.open_param_slots = std::mem::take(&mut open.slots);
            if !followed {
                break;
            }
            self.fold_concern_param_sites(app);
        }
        self.open_param_slots.retain(|(key, _)| !is_junction(key));
    }

    /// Replay production+view param observations, then overlay typed
    /// test call sites. Test-only retype rounds do not walk view trees
    /// again — those bodies did not change.
    fn unify_test_params_onto(
        &mut self,
        app: &App,
        snapshot: &HashMap<ParamKey, Vec<Ty>>,
    ) {
        self.inferred_params.clone_from(snapshot);
        self.overlay_test_params(app);
    }

    fn overlay_test_params(&mut self, app: &App) {
        let helpers = &app.helper_method_index;
        // The same shapes and defined methods unification reads, built once.
        let tables = self.unify_memo.tables(|| (Self::param_shapes(app), Self::defined_methods(app)));
        let test_sites = self.collect_test_param_sites(app, helpers);
        self.apply_param_sites(test_sites, &tables.0, &tables.1);
    }

    fn collect_test_param_sites(
        &self,
        app: &App,
        helpers: &HashMap<Symbol, ClassId>,
    ) -> Vec<SendSite> {
        let mut test_sites = Vec::new();
        for module in &app.test_modules {
            if let Some(setup) = &module.setup {
                self.collect_send_sites(setup, Some(&module.name), false, helpers, &[], None, &mut test_sites);
            }
            for body in module.helpers.iter().flat_map(|method| {
                method.params.iter().filter_map(|param| param.default.as_ref())
                    .chain(std::iter::once(&method.body))
            })
                .chain(module.tests.iter().map(|test| &test.body)) {
                self.collect_send_sites(body, Some(&module.name), false, helpers, &[], None, &mut test_sites);
            }
        }
        let helper_names = test_module::test_helper_names(app);
        test_sites.into_iter().filter_map(|(class, method, args, kwargs, recv, from)| {
            self.test_helper_owner(&helper_names, &class, &method)
                .map(|owner| (owner, method, args, kwargs, recv, from))
        }).collect()
    }

    fn apply_param_sites(
        &mut self,
        sites: Vec<SendSite>,
        params_by_method: &ParamShapes,
        defined: &HashSet<ParamKey>,
    ) {
        let unknown = unknown_receiver();
        let sites: Vec<&SendSite> = sites.iter().filter(|site| site.0 != unknown).collect();
        let mut open = OpenSlots::default();
        let observations = self.param_observations(&sites, params_by_method, defined, &mut open);
        self.sidecar_slots.extend(open.sidecar);
        fold_param_observations(&mut self.inferred_params, observations);
    }

    /// Each site placed on the `def` it reaches, in site order. Where a
    /// site lands depends only on its class, method and receiver kind,
    /// so that is worked out once per distinct triple.
    /// Sites map to observations one by one, so large site lists are
    /// split into chunks read in parallel and joined in order: the same
    /// observations, in the same order, and the union of the open slots.
    fn param_observations(
        &self,
        sites: &[&SendSite],
        params_by_method: &ParamShapes,
        defined: &HashSet<ParamKey>,
        open: &mut OpenSlots,
    ) -> Vec<(ParamKey, Vec<Ty>)> {
        let calls: Vec<(&ClassId, &SendSite)> = sites.iter().map(|&site| (&site.0, site)).collect();
        self.call_observations(&calls, params_by_method, defined, open)
    }

    /// [`Self::param_observations`] of each site read as a call of the
    /// class beside it, whatever class the site itself names.
    fn call_observations(
        &self,
        sites: &[(&ClassId, &SendSite)],
        params_by_method: &ParamShapes,
        defined: &HashSet<ParamKey>,
        open: &mut OpenSlots,
    ) -> Vec<(ParamKey, Vec<Ty>)> {
        const CHUNK: usize = 4096;
        let children: std::sync::OnceLock<HashMap<&ClassId, Vec<&ClassId>>> = std::sync::OnceLock::new();
        let lookups: std::sync::OnceLock<ModuleHosts<'_>> = std::sync::OnceLock::new();
        if sites.len() <= CHUNK || crate::par::workers_for(sites.len() / CHUNK + 1) == 1 {
            let mut defaulted_local: HashSet<(ParamKey, usize)> = HashSet::default();
            let obs = self.param_observations_of(
                sites,
                params_by_method,
                defined,
                open,
                &children,
                &lookups,
                &mut defaulted_local,
            );
            if !defaulted_local.is_empty() {
                self.defaulted_param_slots
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(defaulted_local);
            }
            return obs;
        }
        let chunks: Vec<&[(&ClassId, &SendSite)]> = sites.chunks(CHUNK).collect();
        let parts = crate::par::map(&chunks, |chunk| {
            let mut part_open = OpenSlots::default();
            let mut part_defaulted: HashSet<(ParamKey, usize)> = HashSet::default();
            let obs = self.param_observations_of(
                chunk,
                params_by_method,
                defined,
                &mut part_open,
                &children,
                &lookups,
                &mut part_defaulted,
            );
            (obs, part_open, part_defaulted)
        });
        let mut observations = Vec::with_capacity(parts.iter().map(|(obs, _, _)| obs.len()).sum());
        let mut defaulted_guard = None;
        for (obs, part_open, part_defaulted) in parts {
            observations.extend(obs);
            open.slots.extend(part_open.slots);
            open.forwards.extend(part_open.forwards);
            open.sidecar.extend(part_open.sidecar);
            if !part_defaulted.is_empty() {
                defaulted_guard
                    .get_or_insert_with(|| {
                        self.defaulted_param_slots.lock().unwrap_or_else(|e| e.into_inner())
                    })
                    .extend(part_defaulted);
            }
        }
        observations
    }

    /// A site's argument types are copied only once it is known to reach
    /// a `def` of the app.
    #[allow(clippy::too_many_arguments)]
    fn param_observations_of<'a>(
        &'a self,
        sites: &[(&ClassId, &SendSite)],
        params_by_method: &ParamShapes,
        defined: &'a HashSet<ParamKey>,
        open: &mut OpenSlots,
        children: &std::sync::OnceLock<HashMap<&'a ClassId, Vec<&'a ClassId>>>,
        lookups: &std::sync::OnceLock<ModuleHosts<'a>>,
        defaulted: &mut HashSet<(ParamKey, usize)>,
    ) -> Vec<(ParamKey, Vec<Ty>)> {
        let mut placed: HashMap<(&ClassId, &Symbol, SiteRecv, Option<&Symbol>), Vec<ParamKey>> = HashMap::default();
        let mut observations = Vec::new();
        for &(class_id, (_, method, arg_tys, kw_tys, recv, from)) in sites {
            let keys = placed
                .entry((class_id, method, *recv, from.as_ref()))
                .or_insert_with(|| {
                    let Some(key) = self.param_key(defined, class_id.clone(), method.clone(), *recv) else { return Vec::new() };
                    let children = children.get_or_init(|| self.subclasses_by_parent());
                    let below = self.overrides_below(children, defined, class_id, &key, from.as_ref());
                    let beside = if *recv == SiteRecv::Instance && !defined.contains(&key) && self.classes.get(class_id).is_some_and(|c| c.is_module) {
                        lookups.get_or_init(|| self.module_hosts(defined)).answers(defined, class_id, method)
                    } else {
                        Vec::new()
                    };
                    std::iter::once(key).chain(below).chain(beside).collect()
                });
            for key in keys.iter() {
                // Not the placed row: keyword placement pads the slots a call leaves to their defaults with the same `Var`.
                let positional = arg_tys.len().saturating_sub(usize::from(kw_tys.group));
                // Not by name onto a parameter that is no keyword: `label(name: 1)` hands `def label(name)` the whole Hash.
                let hash_bound = |shape: &&ParamShape| {
                    !shape.keywords_by_kind
                        // Not where a `**opts` takes the keys no keyword names.
                        && !shape.slots.iter().any(|(_, kind)| matches!(kind, ParamKind::KeywordRest))
                        && !kw_tys.keys.is_empty()
                        && params_by_method.keyword_named.get(key).and_then(|named| named.as_ref())
                            .is_some_and(|named| {
                                !kw_tys.keys.iter().any(|(k, _)| named.contains(k))
                                    // Nor onto a keyword, where Ruby raises: `to_csv(option: x)` over `def to_csv(company:)`.
                                    && shape.slots.get(positional).is_some_and(|(name, _)| !named.contains(name))
                            })
                };
                let direct = params_by_method.get(key);
                // Not after a positional argument: `Span.new(1, high: 2)` hands `high` the whole Hash.
                let by_member = params_by_method.struct_keywords.get(key).filter(|_| kw_tys.group && positional == 0);
                let shape = if by_member.is_some() { by_member } else if direct.as_ref().is_some_and(hash_bound) { None } else { direct.or_else(|| {
                    // Not an includer whose own `def`s disagree: Ruby runs those, never the module's.
                    if params_by_method.poisoned.contains(key) {
                        return None;
                    }
                    let (shape, keyword_named) = self.included_param_shape(key, params_by_method)?;
                    // Not past a `*rest`: a row puts every positional after it in the rest slot,
                    // so a keyword placed on its own index would read as one more rest element.
                    if shape.slots.iter().any(|(_, kind)| matches!(kind, ParamKind::Rest)) {
                        return None;
                    }
                    // The module's shape places a key by name, keyword or not, so
                    // only where every key names a source keyword: `f(name: x)`
                    // against `def f(name)` binds the whole Hash, as Ruby does.
                    // A call with no keyword group places nothing.
                    let by_keyword = kw_tys.splat.is_none()
                        && !kw_tys.anonymous_forward
                        && if kw_tys.keys.is_empty() {
                            !kw_tys.group
                        } else {
                            kw_tys.keys.iter().all(|(k, _)| keyword_named.contains(k))
                        };
                    by_keyword.then_some(shape)
                }) };
                for (i, t) in arg_tys.iter().take(positional).enumerate() {
                    // Not skipped without a shape: a concern's method keys to the includer, which has none, and its row folds into the module's.
                    let plain = shape.is_none_or(|s| s.slots.get(i).is_some_and(|(_, kind)| matches!(kind, ParamKind::Required | ParamKind::Optional)));
                    if plain && leaves_unknown(t) {
                        open.slots.insert((key.clone(), i));
                    }
                    if plain && let Some((_, from)) = kw_tys.forwarded.iter().find(|(at, _)| *at == i) {
                        open.forwards.insert((from.clone(), (key.clone(), i)));
                    }
                }
                if self.sidecar_slots.wanted && !kw_tys.loose.is_empty() {
                    let sidecar_shape = if by_member.is_some() { by_member } else if direct.as_ref().is_some_and(hash_bound) { None } else { direct.or_else(|| self.included_param_shape(key, params_by_method).map(|(shape, _)| shape)) };
                    open.sidecar.note(key, sidecar_shape.map(|shape| shape.slots.as_slice()), positional, &kw_tys.loose);
                }
                let kw_placed = if by_member.is_some() && kw_tys.splat.is_some() {
                    // Not the Hash's value type: it joins what every member is given.
                    SiteKeywords { keys: Vec::new(), splat: Some(Ty::Untyped), ..kw_tys.clone() }
                } else {
                    kw_tys.clone()
                };
                let arg_tys = Self::place_keyword_args(shape, arg_tys.clone(), kw_placed);
                match shape {
                    Some(shape) => {
                        // Not a positional argument nobody typed: the join leaves it out (`open_param_slots`), the default unused.
                        // A module's shape (`included_param_shape`): its flattened keyword a key filled is not left to its default.
                        let from_module = params_by_method.get(key).is_none();
                        for (i, (name, kind)) in shape.slots.iter().enumerate() {
                            let left = match kind {
                                ParamKind::Optional => {
                                    i >= positional && !(from_module && kw_tys.keys.iter().any(|(k, _)| k == name))
                                }
                                // Not only an untyped slot: a `**h` whose keys are unknown may leave the keyword out, as `only: nil` defaults.
                                ParamKind::Keyword { required: false } => {
                                    arg_tys.get(i).is_none_or(|t| t.is_unknown())
                                        || (kw_tys.splat.is_some() && !kw_tys.keys.iter().any(|(k, _)| k == name))
                                }
                                _ => false,
                            };
                            if left {
                                defaulted.insert((key.clone(), i));
                            }
                        }
                    }
                    None => {
                        defaulted.insert((key.clone(), usize::MAX));
                    }
                }
                observations.push((key.clone(), arg_tys));
            }
        }
        observations
    }

    fn subclasses_by_parent(&self) -> HashMap<&ClassId, Vec<&ClassId>> {
        let mut children: HashMap<&ClassId, Vec<&ClassId>> = HashMap::default();
        for (id, info) in &self.classes {
            if let Some(parent) = &info.parent {
                children.entry(parent).or_default().push(id);
            }
        }
        children
    }

    fn module_hosts<'a>(&'a self, defined: &'a HashSet<ParamKey>) -> ModuleHosts<'a> {
        // Ruby's `include`: each module goes in right after the class, with its own ancestors behind it, and one that is
        // there already keeps its place, the rest going in behind it.
        fn modules<'a>(
            classes: &'a HashMap<ClassId, ClassInfo>,
            of: &'a ClassId,
            inherited: &[&'a ClassId],
            depth: usize,
            expanded: &mut HashMap<&'a ClassId, Vec<&'a ClassId>>,
        ) -> Vec<&'a ClassId> {
            let mut out: Vec<&'a ClassId> = Vec::new();
            let Some(info) = classes.get(of).filter(|_| depth < 32) else { return out };
            for module in &info.includes {
                if !expanded.contains_key(module) {
                    // Entered before its own modules: two that include each other end here.
                    expanded.insert(module, Vec::new());
                    let own = modules(classes, module, &[], depth + 1, expanded);
                    expanded.insert(module, own);
                }
                let mut at = 0;
                for m in std::iter::once(module).chain(expanded[module].iter().copied()) {
                    if inherited.contains(&m) {
                        continue;
                    }
                    match out.iter().position(|have| *have == m) {
                        Some(have) => at = have + 1,
                        None => {
                            out.insert(at, m);
                            at += 1;
                        }
                    }
                }
            }
            out
        }
        let mut expanded = HashMap::default();
        let mut hosts = ModuleHosts { lookups: Vec::new(), by_module: HashMap::default(), names: defined.iter().map(|key| &key.1).collect() };
        for (id, _) in self.classes.iter().filter(|(_, c)| !c.is_module) {
            let mut chain = vec![id];
            while let Some(parent) = self.classes.get(chain[chain.len() - 1]).and_then(|c| c.parent.as_ref())
                && chain.len() < 64
                && !chain.contains(&parent)
            {
                chain.push(parent);
            }
            // From the top down: Ruby adds no module a superclass has already.
            let mut lookup: Vec<&ClassId> = Vec::new();
            for class in chain.into_iter().rev() {
                let added = modules(&self.classes, class, &lookup, 0, &mut expanded);
                lookup = std::iter::once(class).chain(added).chain(lookup).collect();
            }
            if lookup.len() > 1 {
                for module in lookup.iter().filter(|c| self.classes.get(**c).is_some_and(|c| c.is_module)) {
                    hosts.by_module.entry(*module).or_default().push(hosts.lookups.len());
                }
                hosts.lookups.push(lookup);
            }
        }
        hosts
    }

    /// The `def`s of `key`'s method that subclasses of the receiver's class put in front of `key`'s: Ruby runs them when the receiver is one of those subclasses.
    fn overrides_below(
        &self,
        children: &HashMap<&ClassId, Vec<&ClassId>>,
        defined: &HashSet<ParamKey>,
        receiver: &ClassId,
        key: &ParamKey,
        from: Option<&Symbol>,
    ) -> Vec<ParamKey> {
        // Not for a call on another object: its static class is a bound, and joining every override's row with it widened the serializers' copies to `untyped`.
        let Some(from) = from else { return Vec::new() };
        let (_, method, side) = key;
        let mut out = Vec::new();
        let mut seen: crate::det::HashSet<&ClassId> = Default::default();
        let mut stack: Vec<&ClassId> = children.get(receiver).cloned().unwrap_or_default();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) || defined.contains(&(id.clone(), from.clone(), *side)) {
                continue;
            }
            let own = (id.clone(), method.clone(), *side);
            if defined.contains(&own) && own != *key {
                out.push(own);
            }
            stack.extend(children.get(id).into_iter().flatten().copied());
        }
        out.sort();
        out
    }

    /// The shape of the module `def` a call keyed to an includer reaches.
    ///
    /// A concern's method keys to the class that includes it, which
    /// declares no `def` of its own and so has no row in `param_shapes`;
    /// `fold_concern_param_sites` moves the row onto the module later.
    /// Without the module's shape here, `place_keyword_args` left the
    /// call's kwargs Hash where it sits, and `def label(name: nil,
    /// pinned: false)` called `label(name: "x", pinned: true)` typed
    /// `name` as `Hash[Symbol, (String | bool)]`.
    ///
    /// Searched the way the fold searches: the class's own includes and
    /// its ancestors', module→module includes followed. `None` when no
    /// module defines it, or when two that do disagree on the shape. A
    /// module whose own `def`s of it disagree (a poisoned entry) counts
    /// as a disagreement, not as a module to skip: it may be the one
    /// Ruby reaches. Leaving the Hash where it is was the behaviour
    /// before. Beside the shape, the names of the parameters that were
    /// keywords in the source, flattened or not.
    fn included_param_shape<'a>(
        &self,
        key: &ParamKey,
        params_by_method: &'a ParamShapes,
    ) -> Option<(&'a ParamShape, &'a BTreeSet<Symbol>)> {
        let (class_id, method, side) = key;
        let mut queue: Vec<ClassId> = Vec::new();
        let mut cur = Some(class_id.clone());
        let mut depth = 0;
        while let Some(cid) = cur {
            let Some(c) = self.classes.get(&cid) else { break };
            queue.extend(c.includes.iter().cloned());
            depth += 1;
            if depth > 32 {
                break;
            }
            cur = c.parent.clone();
        }
        let mut seen: HashSet<ClassId> = HashSet::default();
        let mut found: Option<(&'a ParamShape, &'a BTreeSet<Symbol>)> = None;
        let mut qi = 0;
        while qi < queue.len() {
            let m = queue[qi].clone();
            qi += 1;
            if !seen.insert(m.clone()) {
                continue;
            }
            let module_key = (m.clone(), method.clone(), *side);
            if params_by_method.poisoned.contains(&module_key) {
                return None;
            }
            if let Some(shape) = params_by_method.get(&module_key) {
                // Its `def`s disagree on which parameters were keywords.
                let Some(Some(keyword_named)) = params_by_method.keyword_named.get(&module_key) else {
                    return None;
                };
                match found {
                    Some(prev) if prev != (shape, keyword_named) => return None,
                    _ => found = Some((shape, keyword_named)),
                }
            }
            if let Some(ci) = self.classes.get(&m) {
                queue.extend(ci.includes.iter().cloned());
            }
        }
        found
    }

    /// The parameter row a call of `method` on `class_id` records under.
    fn param_key(&self, defined: &HashSet<ParamKey>, class_id: ClassId, method: Symbol, recv: SiteRecv) -> Option<ParamKey> {
        // `Job.perform_later(x)` runs `Job#perform(x)`: ActiveJob serializes the arguments and hands them back as they were.
        let method = match method.as_str() {
            "perform_later" | "perform_now"
                if recv == SiteRecv::Class
                    && !defined.contains(&(class_id.clone(), method.clone(), MethodReceiver::Class))
                    && self.classes.get(&class_id).is_some_and(|c| c.class_methods.contains_key(&method)) =>
            {
                Symbol::from("perform")
            }
            _ => method,
        };
        let want = if recv == SiteRecv::Instance { MethodReceiver::Instance } else { MethodReceiver::Class };
        let on_side = self.inherited_param_owner(defined, class_id.clone(), &method, Some(want));
        // Not the nearest `def` of either side: `Child.fetch` reaches `Grand.fetch` past a `Base#fetch`.
        let class_id = if defined.contains(&(on_side.clone(), method.clone(), want)) {
            on_side
        } else {
            self.inherited_param_owner(defined, class_id, &method, None)
        };
        let side = Self::param_side(defined, &class_id, &method, recv)?;
        Some((class_id, method, side))
    }

    /// Every `(class, method)` the app defines, by name.
    fn defined_methods(app: &App) -> HashSet<ParamKey> {
        let mut defined: HashSet<ParamKey> = HashSet::default();
        for lc in &app.library_classes {
            for m in lc.methods() {
                defined.insert((lc.name.clone(), m.name.clone(), m.receiver));
            }
        }
        for model in &app.models {
            for m in model.methods() {
                defined.insert((model.name.clone(), m.name.clone(), m.receiver));
            }
        }
        for c in &app.controllers {
            for a in c.actions() {
                defined.insert((c.name.clone(), a.name.clone(), MethodReceiver::Instance));
            }
            // A subclass's class-body macro call reaches the class method
            // on the controller that defines it.
            for m in c.class_methods() {
                defined.insert((c.name.clone(), m.name.clone(), MethodReceiver::Class));
            }
        }
        defined
    }

    // Not the receiver's side alone: `UserMailer.welcome(user)` runs an instance `def`, and `self.class.get` beside only `def get` is a gem's (HTTParty's).
    fn param_side(defined: &HashSet<ParamKey>, owner: &ClassId, method: &Symbol, recv: SiteRecv) -> Option<MethodReceiver> {
        let has = |side| defined.contains(&(owner.clone(), method.clone(), side));
        match (has(MethodReceiver::Instance), has(MethodReceiver::Class)) {
            (true, true) if recv == SiteRecv::Instance => Some(MethodReceiver::Instance),
            (_, true) => Some(MethodReceiver::Class),
            (true, false) if recv == SiteRecv::DotClass => None,
            _ => Some(MethodReceiver::Instance),
        }
    }

    /// The class whose `def` a call keyed to `class` reaches.
    ///
    /// A receiverless call is keyed to the class it is written in, and
    /// the `def` may sit on an ancestor: a base controller defines
    /// `sign_in_and_render(user)` and only its subclasses call it, so
    /// the observation matched no `def` and the parameter stayed `Var`.
    ///
    /// Walks Ruby's lookup order: the class, the modules it includes,
    /// then its parent. A class that defines the method keeps the site.
    /// A site that reaches an included module first stays where it is —
    /// `fold_concern_param_sites` owns that case — as does a chain with
    /// no definer.
    fn inherited_param_owner(
        &self,
        defined: &HashSet<ParamKey>,
        class: ClassId,
        method: &Symbol,
        side: Option<MethodReceiver>,
    ) -> ClassId {
        let defines = |c: &ClassId| {
            [MethodReceiver::Instance, MethodReceiver::Class]
                .into_iter()
                .filter(|s| side.is_none_or(|want| want == *s))
                .any(|s| defined.contains(&(c.clone(), method.clone(), s)))
        };
        let mut cur = class.clone();
        for _ in 0..32 {
            if defines(&cur) {
                return cur;
            }
            let Some(info) = self.classes.get(&cur) else { break };
            let mut modules: Vec<&ClassId> = info.includes.iter().collect();
            let mut seen: HashSet<&ClassId> = HashSet::default();
            while let Some(module) = modules.pop() {
                if !seen.insert(module) {
                    continue;
                }
                if defines(module) {
                    return class;
                }
                if let Some(m) = self.classes.get(module) {
                    modules.extend(m.includes.iter());
                }
            }
            let Some(parent) = &info.parent else { break };
            cur = parent.clone();
        }
        class
    }

    /// The param-table twin of `fold_concern_surfaces`.
    ///
    /// `User.create_bot!(bot_params.to_attrs)` records its argument
    /// under `(User, create_bot!)` — the receiver — while the `def`
    /// lives in the concern, `(User::Bot, create_bot!)`. Nothing joined
    /// the two, so campfire emitted `user.rbs` declaring
    /// `(Hash[Symbol, untyped] attributes)` and `bot.rbs` declaring
    /// `(untyped attributes)` for THE SAME METHOD — and the sidecar
    /// beside the body is the one spinel compiles, so `attributes` was
    /// poly, `attributes.merge(…)` dispatched over every `merge` in the
    /// program, and `ActionDispatch::Flash#merge`'s `sp_StrStrHash *`
    /// took a `sp_SymPolyHash *`.
    ///
    /// Copies the includer's observations onto the defining module,
    /// chasing module→module includes the same way the return-type fold
    /// does. **A method the includer defines ITSELF is skipped**: then
    /// the call sites are evidence about that def, and the module's
    /// same-named method is a different one Ruby never reaches.
    fn fold_concern_param_sites(&mut self, app: &App) {
        let mut module_methods: HashMap<ClassId, BTreeSet<Symbol>> = HashMap::default();
        let mut owned: BTreeSet<(ClassId, Symbol)> = BTreeSet::new();
        for lc in &app.library_classes {
            let names: BTreeSet<Symbol> = lc.methods().map(|m| m.name.clone()).collect();
            for n in &names {
                owned.insert((lc.name.clone(), n.clone()));
            }
            if lc.is_module {
                module_methods.insert(lc.name.clone(), names);
            }
        }
        if module_methods.is_empty() {
            return;
        }
        for model in &app.models {
            for m in model.methods() {
                owned.insert((model.name.clone(), m.name.clone()));
            }
        }

        // A class reaches a module through its own `include`s AND its
        // ancestors' — `SessionsController` calls
        // `start_new_session_for(user)`, defined in `Authentication`,
        // which `ApplicationController` includes. Without the parent
        // walk the site was keyed to the subclass, matched nothing, and
        // the concern's `user` parameter stayed unresolved (the
        // authentication generator's shape, in every Rails 8 app).
        let targets: Vec<(ClassId, Vec<ClassId>)> = self
            .classes
            .iter()
            .map(|(id, _)| {
                let mut includes: Vec<ClassId> = Vec::new();
                let mut cur = Some(id.clone());
                let mut depth = 0;
                while let Some(cid) = cur {
                    let Some(c) = self.classes.get(&cid) else { break };
                    for inc in &c.includes {
                        if !includes.contains(inc) {
                            includes.push(inc.clone());
                        }
                    }
                    depth += 1;
                    if depth > 32 {
                        break;
                    }
                    cur = c.parent.clone();
                }
                (id.clone(), includes)
            })
            .filter(|(_, includes)| !includes.is_empty())
            .collect();
        // `self.classes` is a HashMap: without a fixed order the
        // includers' observations reach the module's slot in a
        // different order every run, and a union's variant order (or
        // any order-sensitive join) leaks into the emitted signature.
        let mut targets = targets;
        targets.sort_by(|a, b| a.0.cmp(&b.0));
        let mut adds: Vec<(ParamKey, Vec<Ty>)> = Vec::new();
        let mut open_adds: Vec<(ParamKey, usize)> = Vec::new();
        let mut defaulted_adds: Vec<(ParamKey, usize)> = Vec::new();
        let mut folds: Vec<(ParamKey, ParamKey)> = Vec::new();
        let defaulted = self.defaulted_param_slots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (id, includes) in targets {
            let mut queue = includes;
            let mut seen: BTreeSet<ClassId> = queue.iter().cloned().collect();
            let mut qi = 0;
            while qi < queue.len() {
                let m = queue[qi].clone();
                qi += 1;
                if let Some(ci) = self.classes.get(&m) {
                    for n in &ci.includes {
                        if seen.insert(n.clone()) {
                            queue.push(n.clone());
                        }
                    }
                }
                let Some(names) = module_methods.get(&m) else { continue };
                for name in names {
                    // The includer's OWN def wins — unless it is this
                    // module's def, spliced in verbatim
                    // (`splice_concern_class_methods_into_includers`).
                    // Then it is one method with two `MethodDef`s and
                    // the observations belong to both.
                    let spliced_from_here = app
                        .concern_spliced_class_methods
                        .get(&id)
                        .and_then(|per| per.get(name))
                        == Some(&m);
                    if !spliced_from_here && owned.contains(&(id.clone(), name.clone())) {
                        continue;
                    }
                    for side in [MethodReceiver::Instance, MethodReceiver::Class] {
                        let from = (id.clone(), name.clone(), side);
                        if let Some(tys) = self.inferred_params.get(&from) {
                            adds.push(((m.clone(), name.clone(), side), tys.clone()));
                            if self.sidecar_slots.wanted {
                                folds.push((from.clone(), (m.clone(), name.clone(), side)));
                            }
                            for i in 0..tys.len() {
                                if self.open_param_slots.contains(&(from.clone(), i)) {
                                    open_adds.push(((m.clone(), name.clone(), side), i));
                                }
                            }
                            // The slots a call left to their defaults, placed by the module's shape;
                            // past the row too (`tint(1)` leaves `tone:`). Not the `usize::MAX` catch-all.
                            for (_, i) in defaulted.range((from.clone(), 0)..(from.clone(), usize::MAX)) {
                                defaulted_adds.push(((m.clone(), name.clone(), side), *i));
                            }
                        }
                    }
                }
            }
        }
        fold_param_observations(&mut self.inferred_params, adds);
        self.open_param_slots.extend(open_adds);
        self.sidecar_slots.folds.extend(folds);
        self.defaulted_param_slots.lock().unwrap_or_else(|e| e.into_inner()).extend(defaulted_adds);
    }

    /// Every (class, method) pair's parameter names and canonical kinds
    /// — the shape `place_keyword_args` needs to put a
    /// call's kwargs on the right slots.
    ///
    /// Keyed the way `inferred_params` is. Two `def`s of one name on
    /// one side (a reopened class) whose shapes differ POISON the entry
    /// rather than pick one: placing keywords from the wrong `def` is
    /// worse than leaving the hash where it sits, which is the
    /// behaviour that stood before this table existed.
    fn param_shapes(app: &App) -> ParamShapes {
        let mut out: HashMap<ParamKey, Option<ParamShape>> = HashMap::default();
        let mut keyword_named: HashMap<ParamKey, Option<BTreeSet<Symbol>>> = HashMap::default();
        let mut record = |class: &ClassId, m: &crate::dialect::MethodDef| {
            let names: BTreeSet<Symbol> =
                // Named keywords only: a `**rest` kept as one (`keyword` and `rest`) binds the Hash, never a key's value.
                m.params.iter().filter(|p| (p.keyword || p.from_keyword) && !p.rest).map(|p| p.name.clone()).collect();
            keyword_named
                .entry((class.clone(), m.name.clone(), m.receiver))
                .and_modify(|slot| {
                    if slot.as_ref() != Some(&names) {
                        *slot = None;
                    }
                })
                .or_insert(Some(names));
            let shape = ParamShape {
                slots: m.params.iter().map(|p| (p.name.clone(), p.ty_kind())).collect(),
                keywords_by_kind: false,
            };
            out.entry((class.clone(), m.name.clone(), m.receiver))
                .and_modify(|slot| {
                    if slot.as_ref() != Some(&shape) {
                        *slot = None;
                    }
                })
                .or_insert(Some(shape));
        };
        for model in &app.models {
            for m in model.methods() {
                record(&model.name, m);
            }
        }
        for lc in &app.library_classes {
            for m in lc.methods() {
                record(&lc.name, m);
            }
        }
        for module in &app.test_modules {
            for method in &module.helpers {
                record(&module.name, method);
            }
        }

        // A controller helper's keywords are call-site evidence too:
        // without its shape, `describe(name: "gear", count: 2)` against
        // `def describe(name:, count:)` typed the first slot with the
        // whole kwargs Hash. Same slot order the controller lowering
        // builds (`Action::formal_params`).
        for controller in &app.controllers {
            // Copied Concern class methods keep their source keywords
            // (`ingest::class_attribute`), so a key binds by kind too.
            for m in controller.class_methods() {
                let shape = ParamShape {
                    slots: m.params.iter().map(|p| (p.name.clone(), p.ty_kind())).collect(),
                    keywords_by_kind: true,
                };
                out.entry((controller.name.clone(), m.name.clone(), MethodReceiver::Class))
                    .and_modify(|slot| {
                        if slot.as_ref() != Some(&shape) {
                            *slot = None;
                        }
                    })
                    .or_insert(Some(shape));
            }
            for a in controller.actions() {
                let shape: Vec<(Symbol, ParamKind)> =
                    a.formal_params().iter().map(|p| (p.name.clone(), p.ty_kind())).collect();
                // Controller lowering keeps every keyword a keyword, so a
                // key binds by kind here, never to a same-named positional.
                let shape = ParamShape { slots: shape, keywords_by_kind: true };
                out.entry((controller.name.clone(), a.name.clone(), MethodReceiver::Instance))
                    .and_modify(|slot| {
                        if slot.as_ref() != Some(&shape) {
                            *slot = None;
                        }
                    })
                    .or_insert(Some(shape));
            }
        }
        let mut shapes = ParamShapes { keyword_named, ..ParamShapes::default() };
        for (k, v) in out {
            match v {
                Some(v) => {
                    shapes.by_key.insert(k, v);
                }
                None => {
                    shapes.poisoned.insert(k);
                }
            }
        }
        let structs_kept = app.struct_constants_kept();
        for class in app.library_classes.iter().filter(|class| structs_kept.contains(&class.name)) {
            let Some(crate::dialect::LibraryClassOrigin::StructConstant { keyword_init: false, positional_written: false, .. }) = class.origin else { continue };
            let key = (class.name.clone(), Symbol::from("initialize"), MethodReceiver::Instance);
            let Some(shape) = shapes.by_key.get(&key) else { continue };
            let slots = shape.slots.iter().map(|(name, _)| (name.clone(), ParamKind::Keyword { required: false })).collect();
            shapes.struct_keywords.insert(key, ParamShape { slots, keywords_by_kind: true });
        }
        shapes
    }

    /// `def last(*words, klass)`: Ruby fills a required parameter after the rest from the end of the call's
    /// arguments, and the rest takes what is between, so each is read there rather than at its own index.
    fn place_after_rest(shape: &ParamShape, arg_tys: Vec<Ty>) -> Vec<Ty> {
        let Some(rest) = shape.slots.iter().position(|(_, kind)| matches!(kind, ParamKind::Rest)) else { return arg_tys };
        let after = shape.slots[rest + 1..].iter().take_while(|(_, kind)| matches!(kind, ParamKind::Required)).count();
        if after == 0 || arg_tys.len() < rest + after {
            return arg_tys;
        }
        let between = &arg_tys[rest..arg_tys.len() - after];
        let gathered = match between {
            [] => Ty::Var { var: crate::ident::TyVar(0) },
            [first, others @ ..] if others.iter().all(|t| t == first) => first.clone(),
            _ => Ty::Untyped,
        };
        let mut placed = arg_tys[..rest].to_vec();
        placed.push(gathered);
        placed.extend_from_slice(&arg_tys[arg_tys.len() - after..]);
        placed
    }

    /// Place a call's trailing keyword arguments on the parameter slots
    /// they bind to, replacing the single slot the kwargs hash occupies.
    ///
    /// The gate is that EVERY key names a declared parameter — keyword
    /// OR positional. Positional too because `ingest::library_class`
    /// lowers a helper's optional keyword to a positional-with-default
    /// (`room_display_name(room, for_user = Current.user)`) and
    /// `lower::helper_kwargs` moves the call sites to match only AFTER
    /// analysis; in between, a keyword-matching rule bound the whole
    /// `{for_user: nil}` hash to the positional slot and the parameter
    /// was typed `Hash[Symbol, nil]`, which made `room.users.without(
    /// for_user)` a hash condition and the helper's chain untyped. A
    /// `**attributes`-style helper — `link_to_room(room, id: …,
    /// class: …)` binding one Hash to a positional `attributes` — has
    /// no parameter named `id` or `class`, so it is untouched by
    /// construction; this is the same names-not-types rule
    /// `lower::helper_kwargs` applies to the call sites themselves.
    ///
    /// Keywords the site omits keep their `Var` slot: a call that does
    /// not pass an optional keyword is no evidence about its type, and
    /// `unify_param_ty` reads `Var` as exactly that.
    fn place_keyword_args(
        shape: Option<&ParamShape>,
        mut arg_tys: Vec<Ty>,
        kw: SiteKeywords,
    ) -> Vec<Ty> {
        if let Some(shape) = shape.filter(|s| s.keywords_by_kind || kw.anonymous_forward) {
            if kw.group {
                if let Some(placed) =
                    Self::bind_keyword_group(shape, &arg_tys, &kw.keys, kw.splat.as_ref())
                {
                    return placed;
                }
            }
        }
        if !kw.group && let Some(shape) = shape {
            arg_tys = Self::place_after_rest(shape, arg_tys);
        }
        let kw_tys = kw.keys;
        if kw_tys.is_empty() {
            // Ingest erases ** forwarding to the Hash expression itself.
            // A whole bundle cannot prove an individual named keyword's
            // value. Mask only those slots, without moving observations:
            // keyword-rest DOES bind the Hash, and positional/default/rest
            // parameters keep their existing inference contract.
            if let Some(shape) = shape {
                for (observed, (_, kind)) in arg_tys.iter_mut().zip(&shape.slots) {
                    if matches!(kind, ParamKind::Keyword { .. }) {
                        *observed = Ty::Var { var: crate::ident::TyVar(0) };
                    }
                }
            }
            return arg_tys;
        }
        let Some(shape) = shape else {
            return arg_tys;
        };
        let params = &shape.slots;
        // Where a shape keeps its keywords as keywords (a controller
        // helper's), Ruby binds a key only to a keyword slot:
        // `h("text", a: 2)` against `def h(a, **opts)` is `a = "text"`,
        // `opts = {a: 2}`. Positional slots still count for the index.
        let slot_of = |key: &Symbol| {
            params.iter().position(|(n, kind)| {
                n == key && (!shape.keywords_by_kind || matches!(kind, ParamKind::Keyword { .. }))
            })
        };
        // A key no parameter names still leaves the hash alone, unless
        // the slot it would land on is a named keyword: Ruby never binds
        // a kwargs hash to one, so `tagged(label: x, tone: y)` against
        // `def tagged(label:, **rest)` types `label` from `x` and leaves
        // `tone` to the `**rest` it binds to. `**rest` itself is not
        // such a slot: when the hash lands there (`h(1, x: 2)` against
        // `def h(a, **opts)`), Ruby binds `opts` to exactly that hash,
        // so the observation stays where it is. Every slot from the
        // hash's own position on counts, not just that one: with no
        // positional passed, `h(label: 1, tone: 2)` against `def h(prefix
        // = nil, label:, **rest)` binds `label`, never `prefix`.
        let supplied_positionals = arg_tys.len().saturating_sub(1);
        let lands_on_keyword = params
            .iter()
            .skip(supplied_positionals)
            .any(|(_, kind)| matches!(kind, ParamKind::Keyword { .. }));
        if !lands_on_keyword && !kw_tys.iter().all(|(k, _)| slot_of(k).is_some()) {
            return arg_tys;
        }
        arg_tys.pop();
        if arg_tys.len() < params.len() {
            arg_tys.resize(params.len(), Ty::Var { var: crate::ident::TyVar(0) });
        }
        for (k, t) in kw_tys {
            if let Some(i) = slot_of(&k) {
                arg_tys[i] = t;
            }
        }
        arg_tys
    }

    /// A controller helper's call whose last argument is its keyword
    /// group, placed the way Ruby binds it: the positionals fill the
    /// positional slots in order, a key fills the keyword slot that
    /// names it, and the group as a whole never fills a positional.
    /// `spread(1, x: 2)` against `def spread(a, b = nil, **rest)` is
    /// `b = nil`, `rest = {x: 2}`; `forwarded(**opts)` against `def
    /// forwarded(prefix = nil, label:, **rest)` leaves `prefix` at its
    /// default. The Hash goes to `**rest` only when no named keyword
    /// can take part of it, so `**rest` binds exactly that hash, as in
    /// `h(1, x: 2)` against `def h(a, **opts)`; a `**splat`'s unknown
    /// keys leave every named keyword `Var`.
    ///
    /// `None` when the shape takes no keywords at all: Ruby then passes
    /// the group as one positional Hash (`def p(a, b = nil)` called
    /// `p(1, x: 2)` is `b = {x: 2}`), the rule the caller already has.
    fn bind_keyword_group(
        shape: &ParamShape,
        arg_tys: &[Ty],
        keys: &[(Symbol, Ty)],
        splat: Option<&Ty>,
    ) -> Option<Vec<Ty>> {
        let params = &shape.slots;
        let is_named = |kind: &ParamKind| matches!(kind, ParamKind::Keyword { .. });
        let has_named = params.iter().any(|(_, kind)| is_named(kind));
        let rest = params
            .iter()
            .position(|(_, kind)| matches!(kind, ParamKind::KeywordRest));
        if rest.is_none() && !has_named {
            return None;
        }
        let (hash, positionals) = arg_tys.split_last()?;
        let unseen = Ty::Var {
            var: crate::ident::TyVar(0),
        };
        let mut out = vec![unseen; params.len()];
        let positional_slots = params
            .iter()
            .enumerate()
            .filter(|(_, (_, kind))| matches!(kind, ParamKind::Required | ParamKind::Optional))
            .map(|(i, _)| i);
        for (i, t) in positional_slots.zip(positionals) {
            out[i] = t.clone();
        }
        // A keyword the literal does not name may still come from the
        // splat's Hash; when the key is absent it keeps its default,
        // which `param_ty_with_default` joins in.
        if let Some(v) = splat {
            for (i, (_, kind)) in params.iter().enumerate() {
                if is_named(kind) {
                    out[i] = v.clone();
                }
            }
        }
        // The splat merges over the literal, so a named key may still
        // take the splat's value.
        for (key, t) in keys {
            if let Some(i) = params
                .iter()
                .position(|(n, kind)| n == key && is_named(kind))
            {
                out[i] = match splat {
                    Some(v) => crate::analyze::body::union_of(t.clone(), v.clone()),
                    None => t.clone(),
                };
            }
        }
        if let (Some(i), false) = (rest, has_named) {
            out[i] = hash.clone();
        }
        Some(out)
    }

    /// Walk one expression tree, collecting (class_id, method, arg_tys)
    /// for every Send whose receiver type is known. Used by
    /// `unify_params_from_call_sites`. The receiver's type was set by
    /// the most recent typing pass, so call sites whose receivers
    /// resolve to a class flow their args back here; bare-name Sends
    /// against implicit-self use the enclosing class.
    fn defines_source_method(&self, class_id: &ClassId, name: &Symbol, side: SiteRecv) -> bool {
        let mut next = Some(class_id);
        let mut seen = crate::det::HashSet::default();
        while let Some(id) = next {
            if !seen.insert(id) { break; }
            let Some(class) = self.classes.get(id) else { break };
            let own = match side {
                SiteRecv::Instance => &class.source_instance_methods,
                SiteRecv::Class | SiteRecv::DotClass => &class.source_class_methods,
            };
            if own.contains(name) {
                return true;
            }
            next = class.parent.as_ref();
        }
        false
    }

    fn collect_send_sites(
        &self,
        expr: &Expr,
        self_class: Option<&ClassId>,
        class_body: bool,
        helpers: &HashMap<Symbol, ClassId>,
        fwd: &[Symbol],
        caller: Option<&Symbol>,
        out: &mut Vec<SendSite>,
    ) {
        match &*expr.node {
            ExprNode::Send { recv, method, args, block, .. } => {
                // Resolve the receiver class: an explicit receiver
                // typed as a class, or — for an implicit-self call
                // (`period(query)` inside a controller) — the
                // enclosing class. The latter is what lets a sibling
                // method's params be inferred from its self-call sites.
                // A bare send with NO enclosing class is a template
                // body (`errors_for(comment)` in a view): Rails mixes
                // every app helper into every view, so the helper
                // index is the dispatch — attributing the site to the
                // defining helper module is what lets helper params
                // unify from their template call sites.
                let mut via_helper_index = false;
                // Expand Relation / Union / Array elem the way dispatch
                // chases — the reverse call graph now decides retype,
                // so Class-only receivers would leave callers of
                // `records.first.foo` off the frontier.
                let recv_classes: Vec<ClassId> = match recv {
                    // Not dropped: `unify_params_from_call_sites` reads it as a call any class defining the method may take.
                    Some(r) if r.ty.as_ref().is_none_or(|t| t.is_unknown()) && !matches!(&*r.node, ExprNode::Const { .. }) => {
                        vec![unknown_receiver()]
                    }
                    Some(r) if matches!(r.ty, Some(Ty::SelfInstance)) => self_class.cloned().into_iter().collect(),
                    Some(r) => r
                        .ty
                        .as_ref()
                        .map(class_ids_for_call_receiver)
                        .unwrap_or_default(),
                    None => self_class
                        .cloned()
                        .or_else(|| {
                            via_helper_index = true;
                            helpers.get(method).cloned()
                        })
                        .into_iter()
                        .collect(),
                };
                let site_recv = match recv.as_ref().map(|r| &*r.node) {
                    None | Some(ExprNode::SelfRef) if class_body => SiteRecv::Class,
                    Some(ExprNode::Const { .. }) => SiteRecv::Class,
                    _ if recv.as_ref().is_some_and(|r| singleton_of(r.ty.as_ref()).is_some()) => SiteRecv::Class,
                    Some(ExprNode::Send { method: m, args, .. }) if m.as_str() == "class" && args.is_empty() => {
                        SiteRecv::DotClass
                    }
                    _ => SiteRecv::Instance,
                };
                if !recv_classes.is_empty() {
                    // Past a `*list` the positions are unknown: its elements land wherever its length puts them.
                    let spread = args.iter().position(|a| matches!(&*a.node, ExprNode::Splat { .. })).unwrap_or(args.len());
                    // Not for a call on the caller's own self: there the callee's `SelfInstance` is the same object's class, which a subclass narrows.
                    // Not the module itself: its methods run on an includer, and with several of them no one class is the caller.
                    let callers_self = self_class
                        .filter(|_| recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)))
                        .map(|id| match self.classes.get(id) {
                            Some(info) if info.is_module => match self.sole_includers.get(id) {
                                Some(host) => Ty::Class { id: host.clone(), args: Vec::new().into() },
                                None => Ty::Var { var: NO_EVIDENCE },
                            },
                            _ => Ty::Class { id: id.clone(), args: Vec::new().into() },
                        });
                    let at_caller = |t: Ty| match &callers_self {
                        Some(with) => t.subst_self(with),
                        None => t,
                    };
                    let arg_tys: Vec<Ty> = args
                        .iter()
                        .enumerate()
                        .map(|(at, a)| {
                            if at >= spread {
                                return Ty::Untyped;
                            }
                            let t = a.ty.clone().unwrap_or(Ty::Var { var: crate::ident::TyVar(0) });
                            let t = at_caller(class_object_arg_ty(a, t));
                            // Template call sites are evidence of what
                            // callers pass; an `Untyped` arg there
                            // (`errors_for f.object`) means the CALLER's
                            // type is unknown — no evidence — not that
                            // the param accepts anything. Recording it
                            // as Untyped would absorb the whole union
                            // (gradual absorption in dispatch) and erase
                            // the typed sites' information. Scoped to
                            // the helper channel; explicit-receiver and
                            // own-class channels keep their semantics.
                            if via_helper_index && matches!(t, Ty::Untyped) {
                                Ty::Var { var: NO_EVIDENCE }
                            } else if matches!(t, Ty::Var { .. }) && matches!(&*a.node, ExprNode::Var { name, .. } if fwd.contains(name)) {
                                // Not open: the caller's own parameter, which some other site (a test's, say) may type.
                                Ty::Var { var: NO_EVIDENCE }
                            } else {
                                t
                            }
                        })
                        .collect();
                    // The trailing `kwargs: true` hash, harvested by
                    // NAME. Only literal-symbol keys: a `**splat` or a
                    // computed key says nothing about which parameter
                    // the value binds to, and one such key disqualifies
                    // the whole hash (an incomplete map would place
                    // some keywords and silently drop the rest).
                    let keys = match args.last().map(|a| &*a.node) {
                        Some(ExprNode::Hash { entries, kwargs: true }) => {
                            let mut pairs = Vec::with_capacity(entries.len());
                            let mut all_sym = true;
                            for (k, v) in entries {
                                match &*k.node {
                                    ExprNode::Lit { value: Literal::Sym { value } } => {
                                        let t = v
                                            .ty
                                            .clone()
                                            .map(|t| at_caller(class_object_arg_ty(v, t)))
                                            .unwrap_or(Ty::Var { var: crate::ident::TyVar(0) });
                                        let t = if via_helper_index && matches!(t, Ty::Untyped) {
                                            Ty::Var { var: crate::ident::TyVar(0) }
                                        } else {
                                            t
                                        };
                                        pairs.push((value.clone(), t));
                                    }
                                    _ => {
                                        all_sym = false;
                                        break;
                                    }
                                }
                            }
                            if all_sym { pairs } else { Vec::new() }
                        }
                        // The anonymous packet is merged after these
                        // pairs, so it can overwrite every explicit key.
                        // Keep the group as unknown keyword evidence below
                        // instead of inferring the explicit values as final.
                        _ => Vec::new(),
                    };
                    // Whether the last argument is the call's keyword
                    // group at all: a `k: v` list or one with a
                    // `**splat`, never a positional `{…}` literal.
                    let group = matches!(
                        args.last().map(|a| &*a.node),
                        Some(ExprNode::Hash { kwargs: true, .. }
                            | ExprNode::KeywordSplat { .. }
                            | ExprNode::ForwardKeywords
                            | ExprNode::ForwardKeywordsWithPairs { .. })
                    );
                    // The splat merges over the literal, so each literal
                    // key may take the splat's value too.
                    // Not left uninferred: a packet whose keys are unknown may carry any value (`token: nil`), and a named keyword left at `Var` takes its default's type alone, which the `.rbs` then declares.
                    let (keys, splat) = match args.last().map(|a| &*a.node) {
                        Some(ExprNode::KeywordSplat { value }) => match keyword_splat(value) {
                            Some((pairs, v)) => {
                                let v = at_caller(v);
                                let joined = pairs
                                    .into_iter()
                                    .map(|(k, t)| (k, union_of(at_caller(t), v.clone())))
                                    .collect();
                                (joined, Some(v))
                            }
                            None => (keys, Some(at_caller(packet_values(value.ty.as_ref())))),
                        },
                        Some(ExprNode::ForwardKeywords | ExprNode::ForwardKeywordsWithPairs { .. }) => {
                            (Vec::new(), Some(Ty::Untyped))
                        }
                        _ => (keys, None),
                    };
                    let anonymous_forward = matches!(
                        args.last().map(|a| &*a.node),
                        Some(ExprNode::ForwardKeywords | ExprNode::ForwardKeywordsWithPairs { .. })
                    );
                    let side = if class_body { MethodReceiver::Class } else { MethodReceiver::Instance };
                    let forwarded = match (self_class, caller) {
                        (Some(owner), Some(caller)) => args
                            .iter()
                            .enumerate()
                            .take(spread)
                            .filter(|(at, _)| matches!(arg_tys[*at], Ty::Var { var } if var == NO_EVIDENCE))
                            .filter_map(|(at, a)| match &*a.node {
                                ExprNode::Var { name, .. } => fwd.iter().position(|p| p == name).map(|slot| (at, ((owner.clone(), caller.clone(), side), slot))),
                                _ => None,
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    let loose = if self.sidecar_slots.wanted {
                        let own = self_class.zip(caller).filter(|_| recv_classes[0] != unknown_receiver()).map(|(owner, caller)| (owner.clone(), caller.clone(), side));
                        loose_args(args, own.as_ref(), fwd)
                    } else {
                        LooseArgs::default()
                    };
                    let plain = |a: &Expr| !matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::ForwardArgs);
                    let positional = args[..args.len() - usize::from(group)].iter().all(plain).then(|| args.len() - usize::from(group));
                    let kw_tys = SiteKeywords { group, positional, keys, splat, anonymous_forward, forwarded, loose };
                    // `Klass.new(a, b)` hands its arguments to
                    // `initialize` — that is all `Class#new` does with
                    // them — so the site is evidence for the
                    // constructor's params too. Recorded under `new`
                    // alone, `initialize` was seeded with nothing and
                    // every `@x = x` it made came out untyped: lobsters'
                    // `StoriesPaginator.new(scope, …)` passed a typed
                    // `Relation[Story]` and the paginator's `@scope`
                    // still answered `Array[untyped]` to every caller.
                    // A CONSTANT receiver, or the class itself: a bare
                    // `new(…)` / `self.new(…)` in a class method (a value
                    // object's own `def self.parse = new(…)` factory) is the
                    // same `Class#new`. An instance answering `new` is some
                    // other method entirely, and a module has no constructor.
                    let class_side_new = class_body
                        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                        && self_class.is_some_and(|id| self.classes.get(id).is_some_and(|c| !c.is_module));
                    let record_initialize = method.as_str() == "new"
                        && (class_side_new
                            || recv.as_ref().is_some_and(|r| matches!(&*r.node, ExprNode::Const { .. })));
                    let sent = match args.first().map(|a| &*a.node) {
                        Some(ExprNode::Lit { value: Literal::Sym { value } })
                            if matches!(method.as_str(), "send" | "__send__" | "public_send") =>
                        {
                            Some(value.clone())
                        }
                        _ => None,
                    };
                    // Not `recv_classes`: it reads an Array's or a Relation's elements, and their `send` is the container's.
                    let sent_to_elements = recv
                        .as_ref()
                        .and_then(|r| r.ty.as_ref())
                        .is_some_and(|t| !t.is_unknown() && !matches!(t, Ty::SelfInstance) && direct_class_ids(t).is_empty());
                    let on_self = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef) || matches!(r.ty, Some(Ty::SelfInstance)));
                    let from = caller.filter(|_| on_self && !via_helper_index).cloned();
                    for class_id in recv_classes {
                        if let Some(sent) = sent.as_ref().filter(|_| !sent_to_elements && !self.defines_source_method(&class_id, method, site_recv)) {
                            out.push((class_id.clone(), sent.clone(), arg_tys[1..].to_vec(), SiteKeywords { loose: kw_tys.loose.sent(), positional: kw_tys.positional.map(|n| n.saturating_sub(1)), ..kw_tys.clone() }, site_recv, from.clone()));
                        }
                        if record_initialize
                            && !self.data_factories_without_custom_initialize.contains(&class_id)
                        {
                            out.push((
                                class_id.clone(),
                                Symbol::from("initialize"),
                                arg_tys.clone(),
                                kw_tys.clone(),
                                SiteRecv::Instance,
                                None,
                            ));
                        }
                        out.push((class_id, method.clone(), arg_tys.clone(), kw_tys.clone(), site_recv, from.clone()));
                    }
                }
                if let Some(r) = recv { self.collect_send_sites(r, self_class, class_body, helpers, fwd, caller, out); }
                for a in args { self.collect_send_sites(a, self_class, class_body, helpers, fwd, caller, out); }
                if let Some(b) = block {
                    // An eval block's bare sends use its receiver, not the
                    // enclosing method's self. Arguments above still use the caller.
                    if let Some(r) = recv
                        && !matches!(&*r.node, ExprNode::SelfRef)
                        && !matches!(r.ty, Some(Ty::SelfInstance))
                        && self.body_typer().rebinds_block_self(r.ty.as_ref(), method, r.decisions & crate::expr::CLASS_OBJECT_VALUE != 0)
                    {
                        let class_side = r.decisions & crate::expr::CLASS_OBJECT_VALUE != 0 || singleton_of(r.ty.as_ref()).is_some();
                        let owners = r.ty.as_ref().map(eval_block_owners).unwrap_or_default();
                        if owners.is_empty() {
                            self.collect_send_sites(b, None, class_side, &HashMap::default(), fwd, None, out);
                        }
                        for owner in &owners {
                            self.collect_send_sites(b, Some(owner), class_side, helpers, fwd, None, out);
                        }
                    } else {
                        self.collect_send_sites(b, self_class, class_body, helpers, fwd, caller, out);
                    }
                }
            }
            ExprNode::Seq { exprs } | ExprNode::Array { elements: exprs, .. } => {
                for e in exprs { self.collect_send_sites(e, self_class, class_body, helpers, fwd, caller, out); }
            }
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    self.collect_send_sites(k, self_class, class_body, helpers, fwd, caller, out);
                    self.collect_send_sites(v, self_class, class_body, helpers, fwd, caller, out);
                }
            }
            ExprNode::ForwardKeywordsWithPairs { entries } => {
                for (key, value) in entries {
                    self.collect_send_sites(key, self_class, class_body, helpers, fwd, caller, out);
                    self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out);
                }
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                self.collect_send_sites(cond, self_class, class_body, helpers, fwd, caller, out);
                self.collect_send_sites(then_branch, self_class, class_body, helpers, fwd, caller, out);
                self.collect_send_sites(else_branch, self_class, class_body, helpers, fwd, caller, out);
            }
            ExprNode::Case { scrutinee, arms } => {
                self.collect_send_sites(scrutinee, self_class, class_body, helpers, fwd, caller, out);
                for arm in arms {
                    if let Some(g) = &arm.guard { self.collect_send_sites(g, self_class, class_body, helpers, fwd, caller, out); }
                    self.collect_send_sites(&arm.body, self_class, class_body, helpers, fwd, caller, out);
                }
            }
            ExprNode::CaseMatch { scrutinee, arms, else_body } => {
                self.collect_send_sites(scrutinee, self_class, class_body, helpers, fwd, caller, out);
                for arm in arms {
                    arm.pattern.for_each_expr(&mut |e| self.collect_send_sites(e, self_class, class_body, helpers, fwd, caller, out));
                    if let Some((_, g)) = &arm.guard { self.collect_send_sites(g, self_class, class_body, helpers, fwd, caller, out); }
                    self.collect_send_sites(&arm.body, self_class, class_body, helpers, fwd, caller, out);
                }
                if let Some(e) = else_body { self.collect_send_sites(e, self_class, class_body, helpers, fwd, caller, out); }
            }
            ExprNode::MatchPredicate { value, pattern } | ExprNode::MatchRequired { value, pattern } => {
                self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out);
                pattern.for_each_expr(&mut |e| self.collect_send_sites(e, self_class, class_body, helpers, fwd, caller, out));
            }
            ExprNode::BoolOp { left, right, .. }
            | ExprNode::RescueModifier { expr: left, fallback: right } => {
                self.collect_send_sites(left, self_class, class_body, helpers, fwd, caller, out);
                self.collect_send_sites(right, self_class, class_body, helpers, fwd, caller, out);
            }
            ExprNode::Let { value, body, .. } => {
                self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out);
                self.collect_send_sites(body, self_class, class_body, helpers, fwd, caller, out);
            }
            ExprNode::Lambda { body, .. } => self.collect_send_sites(body, self_class, class_body, helpers, fwd, caller, out),
            ExprNode::MethodRef { recv, .. } => {
                if let Some(r) = recv {
                    self.collect_send_sites(r, self_class, class_body, helpers, fwd, caller, out);
                }
            }
            ExprNode::Apply { fun, args, block } => {
                self.collect_send_sites(fun, self_class, class_body, helpers, fwd, caller, out);
                for a in args { self.collect_send_sites(a, self_class, class_body, helpers, fwd, caller, out); }
                if let Some(b) = block { self.collect_send_sites(b, self_class, class_body, helpers, fwd, caller, out); }
            }
            ExprNode::Assign { target, value }
            | ExprNode::OpAssign { target, value, .. } => {
                self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out);
                if let LValue::Attr { recv, .. } = target {
                    self.collect_send_sites(recv, self_class, class_body, helpers, fwd, caller, out);
                }
                if let LValue::Index { recv, index } = target {
                    self.collect_send_sites(recv, self_class, class_body, helpers, fwd, caller, out);
                    self.collect_send_sites(index, self_class, class_body, helpers, fwd, caller, out);
                }
            }
            ExprNode::StringInterp { parts } => {
                for p in parts {
                    if let crate::expr::InterpPart::Expr { expr } = p {
                        self.collect_send_sites(expr, self_class, class_body, helpers, fwd, caller, out);
                    }
                }
            }
            ExprNode::Yield { args } => {
                for a in args { self.collect_send_sites(a, self_class, class_body, helpers, fwd, caller, out); }
            }
            ExprNode::Raise { value } => self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out),
            ExprNode::Return { value } => self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out),
            ExprNode::Super { args, .. } => {
                if let Some(args) = args {
                    for a in args { self.collect_send_sites(a, self_class, class_body, helpers, fwd, caller, out); }
                }
            }
            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                self.collect_send_sites(body, self_class, class_body, helpers, fwd, caller, out);
                for rc in rescues {
                    for c in &rc.classes { self.collect_send_sites(c, self_class, class_body, helpers, fwd, caller, out); }
                    self.collect_send_sites(&rc.body, self_class, class_body, helpers, fwd, caller, out);
                }
                if let Some(e) = else_branch { self.collect_send_sites(e, self_class, class_body, helpers, fwd, caller, out); }
                if let Some(e) = ensure { self.collect_send_sites(e, self_class, class_body, helpers, fwd, caller, out); }
            }
            ExprNode::Next { value } | ExprNode::Break { value } => {
                if let Some(v) = value { self.collect_send_sites(v, self_class, class_body, helpers, fwd, caller, out); }
            }
            ExprNode::Splat { value } | ExprNode::KeywordSplat { value } => {
                self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out)
            }
            ExprNode::MultiAssign { value, .. } => {
                self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out)
            }
            ExprNode::While { cond, body, .. } => {
                self.collect_send_sites(cond, self_class, class_body, helpers, fwd, caller, out);
                self.collect_send_sites(body, self_class, class_body, helpers, fwd, caller, out);
            }
            ExprNode::Range { begin, end, .. } => {
                if let Some(b) = begin { self.collect_send_sites(b, self_class, class_body, helpers, fwd, caller, out); }
                if let Some(e) = end { self.collect_send_sites(e, self_class, class_body, helpers, fwd, caller, out); }
            }
            ExprNode::Cast { value, .. } => self.collect_send_sites(value, self_class, class_body, helpers, fwd, caller, out),
            ExprNode::Lit { .. }
            | ExprNode::Var { .. }
            | ExprNode::Ivar { .. }
            | ExprNode::Const { .. }
            | ExprNode::Retry
            | ExprNode::Redo
            | ExprNode::ForwardArgs
            | ExprNode::ForwardKeywords
            | ExprNode::Defined { .. }
            | ExprNode::SelfRef => {}
        }
    }


    /// Does the catalog classify `method` as a Relation-builder
    /// chain step (e.g., `where`, `limit`, `order`)? True only for
    /// methods with `ChainKind::Builder` in the catalog; falls to
    /// false for Terminal / NotApplicable / unclassified.
    ///
    /// Used by `contribute_send_effect` to skip effect attachment
    /// on Builder Sends — the Relation is lazy, no SQL executes,
    /// and emitting `await` would produce one spurious round-trip
    /// per chain link under async backends.
    fn is_builder_chain(&self, method: &str) -> bool {
        // Relation-context entries excluded for the same reason as
        // `SqliteAdapter::classify_ar_method`: this name-only search
        // must not reclassify names that only exist under the
        // Relation context until Relation-receiver dispatch consumes
        // them (`page`, `per`, `not`, … becoming Builder here would
        // silently drop effect attachment on today's Sends).
        crate::catalog::lookup_any(method)
            .filter(|e| e.receiver != crate::catalog::ReceiverContext::Relation)
            .any(|entry| {
                matches!(entry.chain, crate::catalog::ChainKind::Builder)
            })
    }

}

// AR-method classification moved to `crate::adapter::SqliteAdapter`.
// `Analyzer::contribute_send_effect` consults `self.adapter` instead
// of free helpers; alternate backends plug in via
// `Analyzer::with_adapter`.

/// Does `filter` apply to the action named `action_name`? Rails scopes:
/// - `only: [...]` limits to the listed actions
/// - `except: [...]` excludes the listed actions
/// - both empty → applies to all actions on the controller
/// The expressions a body's value comes from: the last expression of a
/// `Seq`, both branches of an `If`, and every arm of a `case/when`.
/// `None` for a `case/when` without `else`, whose value is nil when no
/// arm matches.
///
/// Shared by the analyzer's relation return ([`body_tail_yields_relation`])
/// and the lowering's (`lower::scope_chain::relation_return_model`), so
/// both read the same branches.
pub(crate) fn value_tails(body: &Expr) -> Option<Vec<&Expr>> {
    match &*body.node {
        ExprNode::Seq { exprs } => value_tails(exprs.last()?),
        ExprNode::If { then_branch, else_branch, .. } => {
            let mut tails = value_tails(then_branch)?;
            tails.extend(value_tails(else_branch)?);
            Some(tails)
        }
        ExprNode::Case { arms, .. } => {
            if !arms.iter().any(|arm| matches!(arm.pattern, crate::expr::Pattern::Wildcard)) {
                return None;
            }
            let mut tails = Vec::new();
            for arm in arms {
                tails.extend(value_tails(&arm.body)?);
            }
            Some(tails)
        }
        _ => Some(vec![body]),
    }
}

/// Does this scope/class-method body *return* a relation? True iff
/// every value tail ([`value_tails`]) is a query-builder chain: the outermost
/// (tail) hop is a chain builder ([`crate::catalog::is_relation_builder_name`],
/// or a Relation-context builder once the receiver is already a chain),
/// a same-model scope call, or a relation root
/// (`all`/`unscoped`/`none`), and the receiver spine walks down
/// through such hops to a recognizable root — implicit self, `self`,
/// or a constant naming this model. Deliberately conservative:
/// a hop carrying a literal block (`select { |s| … }` is
/// `Array#select` — it materializes), a terminal tail
/// (`count`/`pluck`/`first`), a cross-model constant root, or
/// anything unrecognizable returns false, and the caller keeps
/// today's `Array<Self>` typing.
///
/// This is the *typing* twin of `lower::scope_chain`'s
/// `mentions_bare_chain_start`: that predicate decides which class
/// methods get `__rel` threading (a mention anywhere qualifies);
/// this one decides which bodies *return* the relation (only the
/// tail position counts), because only those may declare
/// `Ty::Relation { of: Self }`.
fn body_tail_yields_relation(
    body: &Expr,
    model_id: &ClassId,
    scope_names: &crate::det::HashSet<Symbol>,
) -> bool {
    value_tails(body).is_some_and(|tails| {
        tails.iter().all(|tail| tail_yields_relation(tail, model_id, scope_names))
    })
}

fn tail_yields_relation(
    tail: &Expr,
    model_id: &ClassId,
    scope_names: &crate::det::HashSet<Symbol>,
) -> bool {
    let mut e = tail;
    loop {
        let ExprNode::Send { recv, method, block, .. } = &*e.node else {
            return false;
        };
        // Name-only builders, including aliases (`where!`, `order!`,
        // `left_joins`, `without`). A Relation builder that is also an
        // Instance method (`reload`) counts only once the receiver is
        // already a chain, so a bare `reload` is not a relation root.
        let continuing = matches!(
            recv,
            Some(r) if !matches!(&*r.node, ExprNode::SelfRef | ExprNode::Const { .. })
        );
        let is_builder = crate::catalog::is_relation_builder_name(method.as_str())
            || (continuing && crate::catalog::is_relation_context_builder(method.as_str()));
        let is_scope = scope_names.contains(method);
        let is_root_call = matches!(method.as_str(), "all" | "unscoped");
        if !(is_builder || is_scope || is_root_call) {
            return false;
        }
        if block.is_some() {
            return false;
        }
        match recv {
            None => return true,
            Some(r) => match &*r.node {
                ExprNode::SelfRef => return true,
                // A constant root must name THIS model — a body tail
                // rooted at another model returns a relation over
                // that model, which `Relation { of: Self }` would
                // mistype. (Cross-model class-method returns are the
                // instance-method `UserMethodReturns` family's
                // territory, not this seed's.)
                ExprNode::Const { path } => {
                    return path.last().is_some_and(|last| {
                        model_id
                            .0
                            .as_str()
                            .rsplit("::")
                            .next()
                            .is_some_and(|own| own == last.as_str())
                    });
                }
                _ => e = r,
            },
        }
    }
}

/// What a `scope :name, -> { … }` call returns.
///
/// Three answers, in order:
///
///  1. Body tail is a BUILDER chain rooted at this model
///     (`where(…).order(…)`) → `Relation { of: Self }`, the true lazy
///     relation that chains and class-side delegation resolve.
///  2. Body tail is a relation TERMINAL (`order(:created_at).first`,
///     `where(…).count`) → whatever the catalog says that terminal
///     returns, instantiated against this model. campfire's
///     `scope :original, -> { order(:created_at).first }` is the shape:
///     it yields a Room, and calling it `Array[Room]` is not merely
///     imprecise — it made `room_url(user.rooms.original)` render
///     `/rooms/#<Room:0x…>`, because the route-helper id projection
///     asks the type and an Array is not a record.
///  3. Anything else (block-taking hop, cross-model root, unrecognized
///     tail) → the legacy `Array[Self]` stand-in, whose `Array[Class]`
///     dispatch delegates the same way.
///
/// Shared with the LOWERING-side registry (`build_class_info`), which
/// is what types test bodies. The analyzer's registry and that one are
/// two different maps over the same fact, and a second copy of this
/// rule is exactly how `user.rooms.opens.last` came to type in a
/// controller and not in a test.
pub(crate) fn scope_return_seed(
    body: &Expr,
    model_id: &ClassId,
    scope_names: &crate::det::HashSet<Symbol>,
) -> Ty {
    if body_tail_yields_relation(body, model_id, scope_names) {
        return Ty::Relation { of: model_id.clone() };
    }
    if let Some(kind) = body_tail_terminal_kind(body, model_id, scope_names) {
        return instantiate_return_kind(kind, model_id);
    }
    let record = Ty::Class { id: model_id.clone(), args: vec![].into() };
    // `group_by(&:group)` over this model's relation: Rails' `scope` hands back the body's Hash as it is.
    let tail = match &*body.node {
        ExprNode::Seq { exprs } => exprs.last().unwrap_or(body),
        _ => body,
    };
    if let ExprNode::Send { recv: Some(recv), method, block: Some(_), .. } = &*tail.node
        && matches!(method.as_str(), "group_by" | "index_by")
        && body_tail_yields_relation(recv, model_id, scope_names)
    {
        let value = if method.as_str() == "group_by" { Ty::Array { elem: std::sync::Arc::new(record) } } else { record };
        return Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(value) };
    }
    if maps_rows(body, model_id, scope_names) {
        return Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) };
    }
    Ty::Array { elem: std::sync::Arc::new(record) }
}

/// `where(…).map(&:owner)`: Rails' `scope` hands back the block's values, which are no records of this model.
fn maps_rows(body: &Expr, model_id: &ClassId, scope_names: &crate::det::HashSet<Symbol>) -> bool {
    let tail = match &*body.node {
        ExprNode::Seq { exprs } => exprs.last().unwrap_or(body),
        _ => body,
    };
    matches!(&*tail.node, ExprNode::Send { recv: Some(recv), method, block: Some(_), .. }
        if matches!(method.as_str(), "map" | "collect" | "flat_map" | "filter_map") && body_tail_yields_relation(recv, model_id, scope_names))
}

/// Did [`scope_return_seed`] actually classify this body, or fall back?
///
/// The fallback is `Array[Self]`, which is a safe stand-in for a SCOPE
/// (a scope is a query by construction) but a fabrication for a
/// hand-written class method that happens to live on a model. Callers
/// registering the latter ask this first.
pub(crate) fn body_is_relation_query(
    body: &Expr,
    model_id: &ClassId,
    scope_names: &crate::det::HashSet<Symbol>,
) -> bool {
    body_tail_yields_relation(body, model_id, scope_names)
        || body_tail_terminal_kind(body, model_id, scope_names).is_some()
}

/// The catalog return kind of a scope body's tail TERMINAL, when the
/// receiver it terminates is itself a relation over this model.
///
/// `order(:created_at).first` → `first` is a `ChainKind::Terminal` in
/// `ReceiverContext::Relation` with `ReturnKind::SelfOrNil`, and its
/// receiver `order(:created_at)` is a builder chain rooted here — so
/// the scope returns `Self | Nil`. Reusing `body_tail_yields_relation`
/// for the receiver check is what keeps the two rules from drifting;
/// the guard it applies (no blocks, constant root must name THIS model)
/// applies here unchanged.
fn body_tail_terminal_kind(
    body: &Expr,
    model_id: &ClassId,
    scope_names: &crate::det::HashSet<Symbol>,
) -> Option<crate::catalog::ReturnKind> {
    let tail = match &*body.node {
        ExprNode::Seq { exprs } => exprs.last()?,
        _ => body,
    };
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*tail.node else {
        return None;
    };
    let entry = crate::catalog::lookup(method.as_str(), crate::catalog::ReceiverContext::Relation)?;
    if !matches!(entry.chain, crate::catalog::ChainKind::Terminal) {
        return None;
    }
    if !body_tail_yields_relation(recv, model_id, scope_names) {
        return None;
    }
    // The COUNTED form: `first(n)` / `last(n)` answer an Array of up to
    // n records, where the bare form the catalog names answers one or
    // nil. The count is any single positional argument — campfire's
    // `scope :last_page, -> { ordered.last(PAGE_SIZE) }` passes a
    // concern constant, and the scope seeded `Message | nil`, which
    // every `@messages` in the app then carried into its views. Same
    // predicate as `body::send::counted_first_last`. That one also
    // sees the argument's type; here only the argument's presence is
    // needed. `take(n)` is counted for the scope's return and is not
    // renamed.
    if crate::catalog::counted_relation_terminal(method.as_str(), args.len(), false).is_some()
        || (method.as_str() == "take" && args.len() == 1)
    {
        return Some(crate::catalog::ReturnKind::ArrayOfSelf);
    }
    entry.return_kind
}

/// Record a template's renderer→partial edges under its view name,
/// UNIONED with any already there. A view name is format-blind —
/// campfire's `messages/_message.html.erb` and
/// `messages/_message.json.jbuilder` are both `messages/_message` —
/// and a plain insert let whichever template was walked last win: the
/// jbuilder's empty list erased the ERB's three partials, so
/// `_actions` and `_presentation` had no renderer, no ivar context,
/// and no feeder, and the dead-view walk called them dead.
fn helper_rendered_partials(app: &App, body: &Expr, renderer: &Symbol) -> Vec<Symbol> {
    fn bare_calls(e: &Expr, out: &mut Vec<Symbol>) {
        if let ExprNode::Send { recv, method, .. } = &*e.node {
            if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) {
                out.push(method.clone());
            }
        }
        e.node.for_each_child(&mut |c| bare_calls(c, out));
    }
    let helper_body = |name: &Symbol| -> Option<&Expr> {
        let owner = app.helper_method_index.get(name)?;
        app.library_classes
            .iter()
            .filter(|lc| &lc.name == owner)
            .flat_map(|lc| lc.methods())
            .find(|m| &m.name == name)
            .map(|m| &m.body)
    };
    let mut pending = Vec::new();
    bare_calls(body, &mut pending);
    let mut visited: BTreeSet<Symbol> = BTreeSet::new();
    let mut targets = Vec::new();
    while let Some(name) = pending.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let Some(helper) = helper_body(&name) else { continue };
        let mut throwaway = HashMap::default();
        extract_partial_render_sites(helper, renderer, &mut throwaway, &mut targets);
        bare_calls(helper, &mut pending);
    }
    targets
}

// A computed `instance_variable_set` on an implicit self voids the set only where self can be a controller (its bodies, a mixin's): a class's own or a template's writes its own instance.
fn app_written_ivars(app: &App) -> Option<BTreeSet<Symbol>> {
    fn walk(e: &Expr, self_may_be_controller: bool, out: &mut BTreeSet<Symbol>, dynamic: &mut bool) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Ivar { name }, .. }
            | ExprNode::OpAssign { target: LValue::Ivar { name }, .. } => {
                out.insert(name.clone());
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Ivar { name } = t {
                        out.insert(name.clone());
                    }
                }
            }
            ExprNode::Send { recv, method, args, .. } => match method.as_str() {
                "instance_variable_set" => match args.first().map(|a| &*a.node) {
                    Some(ExprNode::Lit { value: Literal::Str { value } }) => {
                        out.insert(Symbol::from(value.trim_start_matches('@')));
                    }
                    Some(ExprNode::Lit { value: Literal::Sym { value } }) => {
                        out.insert(Symbol::from(value.as_str().trim_start_matches('@')));
                    }
                    _ => {
                        let on_self = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
                        if !on_self || self_may_be_controller {
                            *dynamic = true;
                        }
                    }
                },
                "attr_writer" | "attr_accessor" => {
                    for a in args {
                        if let ExprNode::Lit { value: Literal::Sym { value } } = &*a.node {
                            out.insert(value.clone());
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, self_may_be_controller, out, dynamic));
    }
    let mut out = BTreeSet::new();
    let mut dynamic = false;
    crate::lower::for_each_hook_body_ref(app, &mut |body| walk(body, false, &mut out, &mut dynamic));
    for view in &app.views {
        walk(&view.body, false, &mut out, &mut dynamic);
    }
    for controller in &app.controllers {
        for action in controller.actions() {
            walk(&action.body, true, &mut out, &mut dynamic);
        }
    }
    for lc in app.library_classes.iter().filter(|lc| lc.is_module) {
        for m in lc.methods() {
            walk(&m.body, true, &mut out, &mut dynamic);
        }
    }
    (!dynamic).then_some(out)
}

/// Each instance method whose body is a literal `true` or `false`, takes nothing, and has a name no other method of the
/// app defines (so no subclass or other receiver answers it otherwise).
fn constant_predicates(app: &App) -> HashMap<(ClassId, Symbol), bool> {
    fn record_dynamic_defs(expr: &Expr, defs: &mut HashMap<Symbol, usize>) {
        if let Some(nested) = expr.nested_def() {
            *defs.entry(nested.name.clone()).or_default() += 1;
            for p in &nested.params {
                if let Some(d) = &p.default {
                    record_dynamic_defs(d, defs);
                }
            }
            record_dynamic_defs(&nested.body, defs);
        }
        if let ExprNode::Send { method, args, .. } = &*expr.node {
            match method.as_str() {
                "define_method" | "define_singleton_method" | "stub" => {
                    if let Some(first) = args.first() {
                        match &*first.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => {
                                *defs.entry(value.clone()).or_default() += 1;
                            }
                            ExprNode::Lit { value: Literal::Str { value } } => {
                                *defs.entry(Symbol::from(value.as_str())).or_default() += 1;
                            }
                            _ => {}
                        }
                    }
                }
                "new" | "define" => {
                    for arg in args {
                        if let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node {
                            if value.as_str().ends_with('?') {
                                *defs.entry(value.clone()).or_default() += 1;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        expr.node.for_each_child(&mut |child| record_dynamic_defs(child, defs));
    }

    let mut defs: HashMap<Symbol, usize> = HashMap::default();
    for m in app
        .library_classes
        .iter()
        .flat_map(|c| c.methods())
        .chain(app.models.iter().flat_map(|m| m.methods()))
        .chain(app.test_modules.iter().flat_map(|tm| {
            tm.helpers
                .iter()
                .chain(tm.inner_classes.iter().flat_map(|c| c.methods()))
        }))
    {
        *defs.entry(m.name.clone()).or_default() += 1;
        for p in &m.params {
            if let Some(d) = &p.default {
                record_dynamic_defs(d, &mut defs);
            }
        }
        record_dynamic_defs(&m.body, &mut defs);
    }
    for c in &app.library_classes {
        for (_, val) in c.constants() {
            record_dynamic_defs(val, &mut defs);
        }
        for call in c.calls() {
            record_dynamic_defs(call, &mut defs);
        }
    }
    for tm in &app.test_modules {
        if let Some(setup) = &tm.setup {
            record_dynamic_defs(setup, &mut defs);
        }
        for (_, val) in &tm.constants {
            record_dynamic_defs(val, &mut defs);
        }
        for test in &tm.tests {
            record_dynamic_defs(&test.body, &mut defs);
        }
        for c in &tm.inner_classes {
            for (_, val) in c.constants() {
                record_dynamic_defs(val, &mut defs);
            }
            for call in c.calls() {
                record_dynamic_defs(call, &mut defs);
            }
        }
    }
    let mut out = HashMap::default();
    for c in &app.library_classes {
        for m in c.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.params.is_empty()) {
            let body = match &*m.body.node {
                ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
                _ => &m.body,
            };
            if let ExprNode::Lit { value: Literal::Bool { value } } = &*body.node
                && defs.get(&m.name) == Some(&1)
                && !crate::ruby_core::instance_methods::object_reaches_with_stdlib(m.name.as_str())
            {
                out.insert((c.name.clone(), m.name.clone()), *value);
            }
        }
    }
    out
}

/// Each instance method, of a name no other method of the app defines, that takes only positional parameters and
/// whose body is one condition (`resource.respond_to?(:m) && …`): its parameters and that condition.
fn predicate_bodies(app: &App) -> HashMap<(ClassId, Symbol), (Vec<Symbol>, Expr)> {
    let mut defs: HashMap<Symbol, usize> = HashMap::default();
    for m in app.library_classes.iter().flat_map(|c| c.methods()).chain(app.models.iter().flat_map(|m| m.methods())) {
        *defs.entry(m.name.clone()).or_default() += 1;
    }
    let mut out = HashMap::default();
    for c in &app.library_classes {
        for m in c.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance && !m.params.is_empty()) {
            if defs.get(&m.name) != Some(&1)
                || m.block_param.is_some()
                || m.params.iter().any(|p| p.keyword || p.default.is_some() || p.rest || p.forwarding || p.name.as_str().is_empty())
            {
                continue;
            }
            let body = match &*m.body.node {
                ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
                ExprNode::Seq { .. } => continue,
                _ => &m.body,
            };
            if matches!(&*body.node, ExprNode::BoolOp { .. } | ExprNode::Send { .. }) {
                out.insert((c.name.clone(), m.name.clone()), (m.params.iter().map(|p| p.name.clone()).collect(), body.clone()));
            }
        }
    }
    // A controller's own helpers too (Devise's PasswordsController#unlockable?).
    let mut actions: HashMap<Symbol, usize> = HashMap::default();
    for a in app.controllers.iter().flat_map(|c| c.actions()) {
        *actions.entry(a.name.clone()).or_default() += 1;
    }
    for c in &app.controllers {
        for a in c.actions() {
            if actions.get(&a.name) != Some(&1)
                || defs.contains_key(&a.name)
                || a.params.fields.is_empty()
                || !a.opt_params.is_empty()
                || !a.kw_params.is_empty()
                || a.kwrest_param.is_some()
                || a.block_param.is_some()
                || a.rest_param.is_some()
                || a.anonymous_formal.is_some()
            {
                continue;
            }
            let body = match &*a.body.node {
                ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
                ExprNode::Seq { .. } => continue,
                _ => &a.body,
            };
            if matches!(&*body.node, ExprNode::BoolOp { .. } | ExprNode::Send { .. }) {
                out.insert((c.name.clone(), a.name.clone()), (a.params.fields.keys().cloned().collect(), body.clone()));
            }
        }
    }
    out
}

#[derive(Default)]
pub(crate) struct ClassIvarEntry {
    instance: BTreeSet<Symbol>,
    class: BTreeSet<Symbol>,
    parent: Option<ClassId>,
    /// A computed `instance_variable_set` in it, or in a module it mixes in: any ivar.
    any: bool,
    mixins: Vec<ClassId>,
}

pub(crate) struct ClassIvarWrites {
    classes: HashMap<ClassId, ClassIvarEntry>,
    /// What any module writes, on either side: a module's methods write whichever object mixes it in.
    modules: BTreeSet<Symbol>,
    /// The modules with a computed `instance_variable_set`.
    dynamic_modules: BTreeSet<ClassId>,
    /// Each indexed class's direct subclasses among `classes`, so a lookup walks down from one class instead of up
    /// from every class.
    children: HashMap<ClassId, Vec<ClassId>>,
}

impl ClassIvarWrites {
    fn may_write(&self, class: &ClassId, class_side: bool, name: &Symbol) -> bool {
        if self.modules.contains(name) {
            return true;
        }
        let ancestors = |c: &ClassId| {
            let mut out = vec![c.clone()];
            while let Some(p) = out.last().and_then(|c| self.classes.get(c)).and_then(|e| e.parent.clone()) {
                if out.contains(&p) || out.len() > 64 {
                    break;
                }
                out.push(p);
            }
            out
        };
        let own = ancestors(class);
        // A parent outside the index (ActiveRecord::Base) writes its instances' ivars (`@destroyed`); its class side is
        // the app's to configure.
        if !class_side && own.last().and_then(|c| self.classes.get(c)).and_then(|e| e.parent.as_ref()).is_some_and(|p| !self.classes.contains_key(p) && p.0.as_str() != "Object") {
            return true;
        }
        // The classes whose chain reaches `class` within the 64 links `ancestors` follows: its subclasses, walked down.
        let mut related: Vec<&ClassId> = own.iter().filter(|c| self.classes.contains_key(*c)).collect();
        let mut seen: HashSet<&ClassId> = HashSet::default();
        let mut frontier: Vec<&ClassId> = vec![class];
        seen.insert(class);
        for _ in 0..=64 {
            let mut next = Vec::new();
            for c in frontier {
                if self.classes.contains_key(c) && !own.contains(c) {
                    related.push(c);
                }
                for child in self.children.get(c).into_iter().flatten() {
                    if seen.insert(child) {
                        next.push(child);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        related.into_iter().any(|c| {
            let e = &self.classes[c];
            e.any
                || e.mixins.iter().any(|m| self.dynamic_modules.contains(m))
                || if class_side { e.class.contains(name) } else { e.instance.contains(name) }
        })
    }
}

/// Each positional parameter of a private method that every call of it, a receiverless call from its own class,
#[derive(Clone, Copy)]
struct ClassObjectOwnerFlags {
    constantize_owned: bool,
    safe_constantize_owned: bool,
    class_owned: bool,
    klass_owned: bool,
}

impl ClassObjectOwnerFlags {
    fn from_app(app: &App) -> Self {
        let mut flags = Self {
            constantize_owned: false,
            safe_constantize_owned: false,
            class_owned: false,
            klass_owned: false,
        };
        // Collect transitive modules included into root/String/Reflection classes so
        // an unrelated gem method such as `OrmAdapter::Base#klass` does not disable
        // `ActiveRecord::Reflection::AssociationReflection#klass` or `String#constantize`.
        let mut includes_by_class: crate::det::HashMap<&str, Vec<&str>> = Default::default();
        for lc in &app.library_classes {
            let entry = includes_by_class.entry(lc.name.0.as_str()).or_default();
            for inc in lc.includes() {
                entry.push(inc.0.as_str().trim_start_matches("::"));
            }
        }
        fn expand_mixins<'a>(
            includes_by_class: &crate::det::HashMap<&'a str, Vec<&'a str>>,
            seeds: &[&'a str],
        ) -> crate::det::HashSet<&'a str> {
            let mut set: crate::det::HashSet<&'a str> = seeds.iter().copied().collect();
            let mut queue: Vec<&'a str> = seeds.to_vec();
            while let Some(cur) = queue.pop() {
                if let Some(incs) = includes_by_class.get(cur) {
                    for &inc in incs {
                        if set.insert(inc) {
                            queue.push(inc);
                        }
                    }
                }
            }
            set
        }
        let mut refl_seeds: Vec<&str> = vec!["ActiveRecord::Relation", "Object", "Kernel", "BasicObject"];
        for lc in &app.library_classes {
            let name = lc.name.0.as_str();
            if name.contains("Reflection") {
                refl_seeds.push(name);
            }
        }
        let reflection_owners = expand_mixins(&includes_by_class, &refl_seeds);

        for lc in &app.library_classes {
            let owner = lc.name.0.as_str();
            for m in lc.methods().filter(|m| m.receiver == MethodReceiver::Instance) {
                match m.name.as_str() {
                    "constantize" => flags.constantize_owned = true,
                    "safe_constantize" => flags.safe_constantize_owned = true,
                    "class" => flags.class_owned = true,
                    "klass" if reflection_owners.contains(owner) => flags.klass_owned = true,
                    _ => {}
                }
            }
        }
        for model in &app.models {
            for m in model.methods().filter(|m| m.receiver == MethodReceiver::Instance) {
                match m.name.as_str() {
                    "constantize" => flags.constantize_owned = true,
                    "safe_constantize" => flags.safe_constantize_owned = true,
                    "class" => flags.class_owned = true,
                    _ => {}
                }
            }
        }
        flags
    }
}

/// Collect all local variable names written anywhere inside `e`.
fn collect_written_locals(e: &Expr, out: &mut crate::det::HashSet<Symbol>) {
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            out.insert(name.clone());
        }
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                if let LValue::Var { name, .. } = t {
                    out.insert(name.clone());
                }
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| collect_written_locals(c, out));
}

/// Whether `e` returns an `ActiveRecord::Reflection::AssociationReflection`
/// (from `reflect_on_association` or a block parameter of `reflect_on_all_associations`).
fn is_reflection_expr(e: &Expr, refl_locals: &crate::det::HashSet<Symbol>, flags: ClassObjectOwnerFlags) -> bool {
    if flags.klass_owned {
        return false;
    }
    match &*e.node {
        ExprNode::Var { name, .. } => refl_locals.contains(name),
        ExprNode::Send { recv: Some(_), method, block: None, .. }
            if method.as_str() == "reflect_on_association" =>
        {
            true
        }
        _ => false,
    }
}

/// Whether `ivar` is written anywhere in any opening of `class_name` on `receiver`,
/// excluding the single memoizing `OpAssign` or `initialize` `Assign` at `except_span`.
fn ivar_written_elsewhere(
    openings: &[&crate::dialect::LibraryClass],
    receiver: MethodReceiver,
    ivar: &Symbol,
    except_span: crate::span::Span,
) -> bool {
    fn walk(e: &Expr, ivar: &Symbol, except_span: crate::span::Span, found: &mut bool) {
        if *found {
            return;
        }
        if e.span != except_span {
            match &*e.node {
                ExprNode::Assign { target: LValue::Ivar { name }, .. }
                | ExprNode::OpAssign { target: LValue::Ivar { name }, .. }
                    if name == ivar =>
                {
                    *found = true;
                    return;
                }
                ExprNode::MultiAssign { targets, .. }
                    if targets.iter().any(|t| matches!(t, LValue::Ivar { name } if name == ivar)) =>
                {
                    *found = true;
                    return;
                }
                ExprNode::Send { method, .. } if method.as_str() == "instance_variable_set" => {
                    *found = true;
                    return;
                }
                _ => {}
            }
        }
        e.node.for_each_child(&mut |c| walk(c, ivar, except_span, found));
    }
    let mut found = false;
    for lc in openings {
        for m in lc.methods().filter(|m| m.receiver == receiver) {
            for p in &m.params {
                if let Some(default) = &p.default {
                    walk(default, ivar, except_span, &mut found);
                    if found {
                        return true;
                    }
                }
            }
            walk(&m.body, ivar, except_span, &mut found);
            if found {
                return true;
            }
        }
    }
    found
}

/// Whether `expr` evaluates to a class object (`Some(true)` = non-nil,
/// `Some(false)` = class object or `nil`, `None` = unproven).
#[allow(clippy::too_many_arguments)]
fn expr_class_provenance(
    expr: &Expr,
    classes: &crate::det::HashMap<ClassId, ClassInfo>,
    flags: ClassObjectOwnerFlags,
    locals: &crate::det::HashMap<Symbol, bool>,
    refl_locals: &crate::det::HashSet<Symbol>,
    hash_readers: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol)>,
    current_owner: Option<(&ClassId, MethodReceiver)>,
    safe_memo_ivar: Option<&dyn Fn(&Symbol, crate::span::Span) -> bool>,
) -> Option<bool> {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Nil } => Some(false),
        ExprNode::SelfRef if current_owner.is_some_and(|(_, side)| side == MethodReceiver::Class) => Some(true),
        ExprNode::Const { path } => {
            let name = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
            // Not left to the registry, which seeds no class for Ruby's root ones.
            (matches!(name.as_str(), "Object" | "BasicObject" | "Module" | "Class")
                || classes.contains_key(&ClassId(Symbol::from(name.as_str()))))
            .then_some(true)
        }
        ExprNode::Var { name, .. } => locals.get(name).copied(),
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if args.is_empty() => match method.as_str() {
            "constantize" if !flags.constantize_owned => Some(true),
            "safe_constantize" if !flags.safe_constantize_owned => Some(false),
            "class" if !flags.class_owned => Some(true),
            "klass" if is_reflection_expr(recv, refl_locals, flags) => Some(true),
            "freeze" => expr_class_provenance(recv, classes, flags, locals, refl_locals, hash_readers, current_owner, safe_memo_ivar),
            _ => None,
        },
        ExprNode::OpAssign { target: LValue::Ivar { name }, op: crate::expr::OpAssignOp::OrOr, value } => {
            if safe_memo_ivar.is_some_and(|ok| ok(name, expr.span)) {
                expr_class_provenance(value, classes, flags, locals, refl_locals, hash_readers, current_owner, safe_memo_ivar)
            } else {
                None
            }
        }
        ExprNode::If { then_branch, else_branch, .. } => {
            let a = expr_class_provenance(then_branch, classes, flags, locals, refl_locals, hash_readers, current_owner, safe_memo_ivar)?;
            let b = expr_class_provenance(else_branch, classes, flags, locals, refl_locals, hash_readers, current_owner, safe_memo_ivar)?;
            Some(a && b)
        }
        ExprNode::Seq { exprs } => {
            let mut inner = locals.clone();
            let mut inner_refl = refl_locals.clone();
            let mut last = None;
            for stmt in exprs {
                if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*stmt.node {
                    match expr_class_provenance(value, classes, flags, &inner, &inner_refl, hash_readers, current_owner, safe_memo_ivar) {
                        Some(non_nil) => {
                            inner.insert(name.clone(), non_nil);
                        }
                        None => {
                            inner.remove(name);
                        }
                    }
                    if is_reflection_expr(value, &inner_refl, flags) {
                        inner_refl.insert(name.clone());
                    } else {
                        inner_refl.remove(name);
                    }
                    last = inner.get(name).copied();
                } else {
                    last = expr_class_provenance(stmt, classes, flags, &inner, &inner_refl, hash_readers, current_owner, safe_memo_ivar);
                    // Conservatively drop locals mutated inside conditionals, loops, or blocks.
                    let mut written = crate::det::HashSet::default();
                    collect_written_locals(stmt, &mut written);
                    for w in &written {
                        inner.remove(w);
                        inner_refl.remove(w);
                    }
                }
            }
            last
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if matches!(method.as_str(), "[]" | "fetch") && !args.is_empty() =>
        {
            if !hash_values_class_provenance(recv, classes, flags, locals, refl_locals, hash_readers, current_owner, None) {
                return None;
            }
            if method.as_str() == "fetch" && args.len() >= 2 {
                // Explicit default argument must also be class-valued or nil.
                expr_class_provenance(&args[1], classes, flags, locals, refl_locals, hash_readers, current_owner, safe_memo_ivar)?;
            }
            Some(false)
        }
        _ => None,
    }
}

/// Whether `expr` constructs or reads a Hash whose values are proven class objects (or nil),
/// e.g. a Hash literal of classes, `map.filter_map { |k, n| klass = n.safe_constantize; [k, klass] if klass }.to_h`,
/// or a bare zero-arg private reader proven by `class_object_hash_readers`.
#[allow(clippy::too_many_arguments)]
fn hash_values_class_provenance(
    expr: &Expr,
    classes: &crate::det::HashMap<ClassId, ClassInfo>,
    flags: ClassObjectOwnerFlags,
    locals: &crate::det::HashMap<Symbol, bool>,
    refl_locals: &crate::det::HashSet<Symbol>,
    hash_readers: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol)>,
    current_owner: Option<(&ClassId, MethodReceiver)>,
    safe_memo_ivar: Option<&dyn Fn(&Symbol, crate::span::Span) -> bool>,
) -> bool {
    let pair_val_is_class = |body: &Expr, locals: &crate::det::HashMap<Symbol, bool>| -> bool {
        #[allow(clippy::too_many_arguments)]
        fn check_pair(
            e: &Expr,
            classes: &crate::det::HashMap<ClassId, ClassInfo>,
            flags: ClassObjectOwnerFlags,
            locals: &crate::det::HashMap<Symbol, bool>,
            refl_locals: &crate::det::HashSet<Symbol>,
            hash_readers: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol)>,
            current_owner: Option<(&ClassId, MethodReceiver)>,
        ) -> bool {
            match &*e.node {
                ExprNode::Lit { value: Literal::Nil } => true,
                ExprNode::Array { elements, .. } if elements.len() == 2 => {
                    expr_class_provenance(&elements[1], classes, flags, locals, refl_locals, hash_readers, current_owner, None).is_some()
                }
                ExprNode::If { then_branch, else_branch, .. } => {
                    check_pair(then_branch, classes, flags, locals, refl_locals, hash_readers, current_owner)
                        && check_pair(else_branch, classes, flags, locals, refl_locals, hash_readers, current_owner)
                }
                ExprNode::Seq { exprs } => {
                    let mut inner = locals.clone();
                    let mut last_ok = false;
                    for stmt in exprs {
                        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*stmt.node {
                            match expr_class_provenance(value, classes, flags, &inner, refl_locals, hash_readers, current_owner, None) {
                                Some(non_nil) => {
                                    inner.insert(name.clone(), non_nil);
                                }
                                None => {
                                    inner.remove(name);
                                }
                            }
                            last_ok = false;
                        } else {
                            last_ok = check_pair(stmt, classes, flags, &inner, refl_locals, hash_readers, current_owner);
                            let mut written = crate::det::HashSet::default();
                            collect_written_locals(stmt, &mut written);
                            for w in &written {
                                inner.remove(w);
                            }
                        }
                    }
                    last_ok
                }
                _ => false,
            }
        }
        check_pair(body, classes, flags, locals, refl_locals, hash_readers, current_owner)
    };
    match &*expr.node {
        ExprNode::Hash { entries, .. } if !entries.is_empty() => entries.iter().all(|(_, v)| {
            expr_class_provenance(v, classes, flags, locals, refl_locals, hash_readers, current_owner, None).is_some()
        }),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            current_owner.is_some_and(|(cid, side)| hash_readers.contains(&(cid.clone(), side, method.clone())))
        }
        ExprNode::OpAssign { target: LValue::Ivar { name }, op: crate::expr::OpAssignOp::OrOr, value } => {
            // A retained ivar hash can be mutated across calls (`types[:a] = []`)
            // unless the assigned hash is frozen.
            let is_frozen = matches!(
                &*value.node,
                ExprNode::Send { recv: Some(_), method, args, block: None, .. }
                    if method.as_str() == "freeze" && args.is_empty()
            );
            is_frozen
                && safe_memo_ivar.is_some_and(|ok| ok(name, expr.span))
                && hash_values_class_provenance(value, classes, flags, locals, refl_locals, hash_readers, current_owner, safe_memo_ivar)
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "freeze" && args.is_empty() =>
        {
            hash_values_class_provenance(r, classes, flags, locals, refl_locals, hash_readers, current_owner, safe_memo_ivar)
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "to_h" && args.is_empty() =>
        {
            if let ExprNode::Send { method: iter, block: Some(blk), .. } = &*r.node
                && matches!(iter.as_str(), "filter_map" | "map" | "collect")
                && let ExprNode::Lambda { body, .. } = &*blk.node
            {
                return pair_val_is_class(body, locals);
            }
            false
        }
        ExprNode::Send { recv: Some(_), method, args, block: Some(blk), .. }
            if method.as_str() == "to_h" && args.is_empty() =>
        {
            matches!(&*blk.node, ExprNode::Lambda { body, .. } if pair_val_is_class(body, locals))
        }
        ExprNode::Send { recv: Some(_), method, args, block: Some(blk), .. }
            if method.as_str() == "transform_values" && args.is_empty() =>
        {
            matches!(
                &*blk.node,
                ExprNode::Lambda { body, .. }
                    if expr_class_provenance(body, classes, flags, locals, refl_locals, hash_readers, current_owner, None).is_some()
            )
        }
        _ => false,
    }
}

/// Check every explicit `return` inside `body`. Returns `None` if any `return` is unproven.
fn explicit_returns_proven(
    body: &Expr,
    classes: &crate::det::HashMap<ClassId, ClassInfo>,
    flags: ClassObjectOwnerFlags,
    hash_readers: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol)>,
    current_owner: Option<(&ClassId, MethodReceiver)>,
    safe_memo_ivar: &dyn Fn(&Symbol, crate::span::Span) -> bool,
) -> Option<bool> {
    #[allow(clippy::too_many_arguments)]
    fn walk(
        e: &Expr,
        classes: &crate::det::HashMap<ClassId, ClassInfo>,
        flags: ClassObjectOwnerFlags,
        hash_readers: &crate::det::HashSet<(ClassId, MethodReceiver, Symbol)>,
        current_owner: Option<(&ClassId, MethodReceiver)>,
        safe_memo_ivar: &dyn Fn(&Symbol, crate::span::Span) -> bool,
        all_non_nil: &mut bool,
    ) -> bool {
        let empty = crate::det::HashMap::default();
        let empty_refl = crate::det::HashSet::default();
        match &*e.node {
            ExprNode::Return { value } => {
                match expr_class_provenance(value, classes, flags, &empty, &empty_refl, hash_readers, current_owner, Some(safe_memo_ivar)) {
                    Some(non_nil) => {
                        *all_non_nil = *all_non_nil && non_nil;
                        true
                    }
                    None => false,
                }
            }
            _ => {
                let mut ok = true;
                e.node.for_each_child(&mut |c| {
                    ok = ok && walk(c, classes, flags, hash_readers, current_owner, safe_memo_ivar, all_non_nil);
                });
                ok
            }
        }
    }
    let mut all_non_nil = true;
    walk(body, classes, flags, hash_readers, current_owner, safe_memo_ivar, &mut all_non_nil).then_some(all_non_nil)
}

/// Private zero-arg methods whose body returns a Hash with proven class-object values.
fn class_object_hash_readers(
    app: &App,
    lc_by_name: &crate::det::HashMap<&ClassId, Vec<&crate::dialect::LibraryClass>>,
    classes: &crate::det::HashMap<ClassId, ClassInfo>,
    flags: ClassObjectOwnerFlags,
) -> crate::det::HashSet<(ClassId, MethodReceiver, Symbol)> {
    use crate::dialect::MethodVisibility;
    let empty = crate::det::HashMap::default();
    let empty_refl = crate::det::HashSet::default();
    let empty_hr = crate::det::HashSet::default();
    let mut out = crate::det::HashSet::default();
    for lc in &app.library_classes {
        let openings = lc_by_name.get(&lc.name).map_or(&[][..], Vec::as_slice);
        for m in lc.methods().filter(|m| m.visibility != MethodVisibility::Public && m.params.is_empty()) {
            let safe_memo = |ivar: &Symbol, span: crate::span::Span| !ivar_written_elsewhere(openings, m.receiver, ivar, span);
            let mut explicit_ok = true;
            fn check_returns(
                e: &Expr,
                classes: &crate::det::HashMap<ClassId, ClassInfo>,
                flags: ClassObjectOwnerFlags,
                safe_memo: &dyn Fn(&Symbol, crate::span::Span) -> bool,
                ok: &mut bool,
            ) {
                if !*ok {
                    return;
                }
                if let ExprNode::Return { value } = &*e.node {
                    let empty = crate::det::HashMap::default();
                    let empty_refl = crate::det::HashSet::default();
                    let empty_hr = crate::det::HashSet::default();
                    if !hash_values_class_provenance(value, classes, flags, &empty, &empty_refl, &empty_hr, None, Some(safe_memo)) {
                        *ok = false;
                    }
                    return;
                }
                e.node.for_each_child(&mut |c| check_returns(c, classes, flags, safe_memo, ok));
            }
            if hash_values_class_provenance(&m.body, classes, flags, &empty, &empty_refl, &empty_hr, None, Some(&safe_memo)) {
                check_returns(&m.body, classes, flags, &safe_memo, &mut explicit_ok);
                if explicit_ok {
                    out.insert((lc.name.clone(), m.receiver, m.name.clone()));
                }
            }
        }
    }
    out
}

/// Whether `cond` tests that `is_target(expr)` is nil/falsy (if `negated`) or truthy/non-nil (if `!negated`).
/// Handles boolean combinations (`a && b`, `a || b`) and safe-navigation assignments (`(__safe_nav = x) && ...`).
fn cond_guards_target(cond: &Expr, is_target: &dyn Fn(&Expr) -> bool, negated: bool) -> bool {
    if is_target(cond) {
        return !negated;
    }
    match &*cond.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value }
            if name.as_str().starts_with("__safe_nav") =>
        {
            cond_guards_target(value, is_target, negated)
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } if args.is_empty() => {
            match method.as_str() {
                "!" => cond_guards_target(r, is_target, !negated),
                "nil?" | "blank?" => negated && is_target(r),
                "present?" => !negated && is_target(r),
                _ => false,
            }
        }
        ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, left, right, .. } if !negated => {
            cond_guards_target(left, is_target, false) || cond_guards_target(right, is_target, false)
        }
        ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } if negated => {
            cond_guards_target(left, is_target, true) || cond_guards_target(right, is_target, true)
        }
        _ => false,
    }
}

fn cond_guards_reader(cond: &Expr, reader: &Symbol, negated: bool) -> bool {
    cond_guards_target(
        cond,
        &|e| matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() && method == reader),
        negated,
    )
}

fn cond_guards_local(cond: &Expr, local: &Symbol, negated: bool) -> bool {
    cond_guards_target(
        cond,
        &|e| matches!(&*e.node, ExprNode::Var { name, .. } if name == local),
        negated,
    )
}

fn stmt_exits(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Return { .. } | ExprNode::Next { .. } | ExprNode::Break { .. } => true,
        ExprNode::Send { recv: None, method, .. } if method.as_str() == "raise" => true,
        ExprNode::Seq { exprs } => exprs.last().is_some_and(stmt_exits),
        _ => false,
    }
}

/// Visit every expression in the app (including models, library classes, controllers,
/// views, tests, seeds, boot program, and file programs), yielding `(owner_class, receiver, expr)`.
fn for_each_app_expr<'a>(app: &'a App, f: &mut impl FnMut(Option<(&'a ClassId, MethodReceiver)>, &'a Expr)) {
    for lc in &app.library_classes {
        for m in lc.methods() {
            f(Some((&lc.name, m.receiver)), &m.body);
            for p in &m.params {
                if let Some(d) = &p.default {
                    f(Some((&lc.name, m.receiver)), d);
                }
            }
        }
        for (_, v) in lc.constants() {
            f(Some((&lc.name, MethodReceiver::Class)), v);
        }
        for e in lc.calls().chain(lc.ran.variables()) {
            f(Some((&lc.name, MethodReceiver::Class)), e);
        }
    }
    for model in &app.models {
        for e in model.attribute_defaults.values().chain(model.dependent_guards.values()).chain(model.class_attr_defaults.values()) {
            f(Some((&model.name, MethodReceiver::Class)), e);
        }
        for item in &model.body {
            match item {
                crate::dialect::ModelBodyItem::Method { method: m, .. } => {
                    f(Some((&model.name, m.receiver)), &m.body);
                    for p in &m.params {
                        if let Some(d) = &p.default {
                            f(Some((&model.name, m.receiver)), d);
                        }
                    }
                }
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
                    f(Some((&model.name, MethodReceiver::Class)), expr);
                }
                crate::dialect::ModelBodyItem::Scope { scope, .. } => {
                    f(Some((&model.name, MethodReceiver::Class)), &scope.body);
                    for p in &scope.params {
                        if let Some(d) = &p.default {
                            f(Some((&model.name, MethodReceiver::Class)), d);
                        }
                    }
                }
                crate::dialect::ModelBodyItem::Validation { validation, .. } => {
                    if let Some(e) = &validation.if_cond {
                        f(Some((&model.name, MethodReceiver::Instance)), e);
                    }
                    if let Some(e) = &validation.unless_cond {
                        f(Some((&model.name, MethodReceiver::Instance)), e);
                    }
                    if let Some(e) = &validation.message_proc {
                        f(Some((&model.name, MethodReceiver::Instance)), e);
                    }
                }
                crate::dialect::ModelBodyItem::Callback { callback, .. } => {
                    if let Some(e) = &callback.condition {
                        f(Some((&model.name, MethodReceiver::Instance)), e);
                    }
                }
                crate::dialect::ModelBodyItem::Association { assoc, .. } => {
                    match assoc {
                        crate::dialect::Association::BelongsTo { scope, default, .. } => {
                            if let Some(e) = scope {
                                f(Some((&model.name, MethodReceiver::Class)), e);
                            }
                            if let Some(e) = default {
                                f(Some((&model.name, MethodReceiver::Instance)), e);
                            }
                        }
                        crate::dialect::Association::HasMany { scope, .. }
                        | crate::dialect::Association::HasOne { scope, .. }
                        | crate::dialect::Association::HasAndBelongsToMany { scope, .. } => {
                            if let Some(e) = scope {
                                f(Some((&model.name, MethodReceiver::Class)), e);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for ctrl in &app.controllers {
        for item in &ctrl.body {
            match item {
                crate::dialect::ControllerBodyItem::Action { action, .. } => {
                    f(Some((&ctrl.name, MethodReceiver::Instance)), &action.body);
                    for (_, d) in &action.opt_params {
                        f(Some((&ctrl.name, MethodReceiver::Instance)), d);
                    }
                    for (_, d) in &action.kw_params {
                        if let Some(d) = d {
                            f(Some((&ctrl.name, MethodReceiver::Instance)), d);
                        }
                    }
                }
                crate::dialect::ControllerBodyItem::ClassMethod { method: m, .. } => {
                    f(Some((&ctrl.name, MethodReceiver::Class)), &m.body);
                    for p in &m.params {
                        if let Some(d) = &p.default {
                            f(Some((&ctrl.name, MethodReceiver::Class)), d);
                        }
                    }
                }
                crate::dialect::ControllerBodyItem::Filter { filter, .. } => {
                    if let Some(e) = &filter.if_cond_expr {
                        f(Some((&ctrl.name, MethodReceiver::Instance)), e);
                    }
                    if let Some(e) = &filter.unless_cond_expr {
                        f(Some((&ctrl.name, MethodReceiver::Instance)), e);
                    }
                    if let Some(e) = &filter.block {
                        f(Some((&ctrl.name, MethodReceiver::Instance)), e);
                    }
                }
                crate::dialect::ControllerBodyItem::ClassIvarInit { expr, .. }
                | crate::dialect::ControllerBodyItem::Unknown { expr, .. } => {
                    f(Some((&ctrl.name, MethodReceiver::Class)), expr);
                }
                crate::dialect::ControllerBodyItem::PrivateMarker { .. } => {}
            }
        }
    }
    for view in &app.views {
        f(None, &view.body);
    }
    for tm in &app.test_modules {
        if let Some(s) = &tm.setup {
            f(None, s);
        }
        for t in &tm.tests {
            f(None, &t.body);
        }
        for h in &tm.helpers {
            f(None, &h.body);
        }
        for (_, v) in &tm.constants {
            f(None, v);
        }
        for e in &tm.top_level_loads {
            f(None, e);
        }
        for ic in &tm.inner_classes {
            for m in ic.methods() {
                f(Some((&ic.name, m.receiver)), &m.body);
            }
            for (_, v) in ic.constants() {
                f(Some((&ic.name, MethodReceiver::Class)), v);
            }
            for e in ic.calls().chain(ic.ran.variables()) {
                f(Some((&ic.name, MethodReceiver::Class)), e);
            }
        }
    }
    if let Some(seeds) = &app.seeds {
        f(None, seeds);
    }
    for e in &app.boot_program {
        f(None, e);
    }
    for fp in &app.file_programs {
        for item in &fp.items {
            if let crate::app::ProgramItem::Statement(e) = item {
                f(None, e);
            }
        }
    }
}

/// Whole-app closed-world safety facts for non-module `LibraryClass`es:
/// - `closed_classes`: classes with no subclasses, no escaping constant references,
///   and no string/symbol literal naming their full class path (so `.new` cannot be
///   reached dynamically).
/// - `dynamic_methods`: method names called on any non-const receiver (other than
///   `self` / `self.class`) or passed to `send`/`public_send`/`__send__`.
struct ClosedWorldFacts {
    closed_classes: crate::det::HashSet<ClassId>,
    dynamic_methods: crate::det::HashSet<Symbol>,
}

fn const_path_string(path: &[Symbol]) -> String {
    path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")
}

fn collect_closed_world_facts(app: &App) -> ClosedWorldFacts {
    let mut has_subclass: crate::det::HashSet<String> = Default::default();
    let mut record_parent = |parent: Option<&ClassId>| {
        if let Some(p) = parent {
            let trimmed = p.0.as_str().trim_start_matches("::");
            has_subclass.insert(trimmed.to_string());
            if let Some((_, leaf)) = trimmed.rsplit_once("::") {
                has_subclass.insert(leaf.to_string());
            }
        }
    };
    for lc in &app.library_classes {
        record_parent(lc.parent.as_ref());
    }
    for m in &app.models {
        record_parent(m.parent.as_ref());
    }
    for c in &app.controllers {
        record_parent(c.parent.as_ref());
    }
    for tm in &app.test_modules {
        record_parent(tm.parent.as_ref());
        for ic in &tm.inner_classes {
            record_parent(ic.parent.as_ref());
        }
    }

    let mut escaping_leaves: crate::det::HashSet<String> = Default::default();
    let mut literal_names: crate::det::HashSet<String> = Default::default();
    let mut dynamic_methods: crate::det::HashSet<Symbol> = Default::default();

    fn walk_expr(
        e: &Expr,
        owner: Option<(&ClassId, MethodReceiver)>,
        escaping_leaves: &mut crate::det::HashSet<String>,
        literal_names: &mut crate::det::HashSet<String>,
        dynamic_methods: &mut crate::det::HashSet<Symbol>,
    ) {
        match &*e.node {
            ExprNode::Const { path } => {
                if let Some(leaf) = path.last() {
                    escaping_leaves.insert(leaf.as_str().to_string());
                }
            }
            ExprNode::SelfRef => {
                // Bare `self` in a class method used in value position (not as receiver
                // of a non-reflective send) lets the class object escape.
                if let Some((cid, MethodReceiver::Class)) = owner {
                    let leaf = cid.0.as_str().rsplit("::").next().unwrap_or(cid.0.as_str());
                    escaping_leaves.insert(leaf.to_string());
                }
            }
            ExprNode::MethodRef { name, .. } => {
                dynamic_methods.insert(name.clone());
                if name.as_str() == "new"
                    && let Some((cid, _)) = owner
                {
                    let leaf = cid.0.as_str().rsplit("::").next().unwrap_or(cid.0.as_str());
                    escaping_leaves.insert(leaf.to_string());
                }
            }
            ExprNode::Lit { value: Literal::Str { value } } => {
                if value.contains("::") || value.starts_with(|c: char| c.is_ascii_uppercase()) {
                    literal_names.insert(value.clone());
                }
            }
            ExprNode::Lit { value: Literal::Sym { value } } => {
                if value.as_str().contains("::") || value.as_str().starts_with(|c: char| c.is_ascii_uppercase()) {
                    literal_names.insert(value.as_str().to_string());
                }
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                // `self.class` used as a standalone value (not as receiver of a direct send)
                // lets the owning class escape.
                if method.as_str() == "class"
                    && args.is_empty()
                    && matches!(recv.as_ref().map(|r| &*r.node), Some(ExprNode::SelfRef))
                    && let Some((cid, MethodReceiver::Instance)) = owner
                {
                    let leaf = cid.0.as_str().rsplit("::").next().unwrap_or(cid.0.as_str());
                    escaping_leaves.insert(leaf.to_string());
                }
                // Record dynamic send targets (`send`, `public_send`, `__send__`, `method`, `public_method`).
                if matches!(method.as_str(), "send" | "public_send" | "__send__" | "method" | "public_method") {
                    let on_self = recv.is_none()
                        || matches!(recv.as_ref().map(|r| &*r.node), Some(ExprNode::SelfRef));
                    match args.first().map(|a| &*a.node) {
                        Some(ExprNode::Lit { value: Literal::Sym { value } }) => {
                            dynamic_methods.insert(value.clone());
                            if value.as_str() == "new" && on_self && let Some((cid, _)) = owner {
                                let leaf = cid.0.as_str().rsplit("::").next().unwrap_or(cid.0.as_str());
                                escaping_leaves.insert(leaf.to_string());
                            }
                        }
                        Some(ExprNode::Lit { value: Literal::Str { value } }) => {
                            dynamic_methods.insert(Symbol::from(value.as_str()));
                            if value == "new" && on_self && let Some((cid, _)) = owner {
                                let leaf = cid.0.as_str().rsplit("::").next().unwrap_or(cid.0.as_str());
                                escaping_leaves.insert(leaf.to_string());
                            }
                        }
                        _ => {
                            // Unresolved dynamic send on self / implicit receiver marks the enclosing class non-closed.
                            if on_self && let Some((cid, _)) = owner {
                                let leaf = cid.0.as_str().rsplit("::").next().unwrap_or(cid.0.as_str());
                                escaping_leaves.insert(leaf.to_string());
                            }
                        }
                    }
                }
                // Check whether receiver is a known class target (`Const`, `SelfRef`, `self.class`, or implicit `None`).
                let is_self_or_self_class = match recv.as_ref().map(|r| &*r.node) {
                    None => true,
                    Some(ExprNode::SelfRef) => owner.is_some_and(|(_, side)| side == MethodReceiver::Class),
                    Some(ExprNode::Const { .. }) => true,
                    Some(ExprNode::Send { recv: Some(r), method: m, args: a, block: None, .. })
                        if a.is_empty() && m.as_str() == "class" && matches!(&*r.node, ExprNode::SelfRef) =>
                    {
                        true
                    }
                    _ => false,
                };
                if !is_self_or_self_class {
                    dynamic_methods.insert(method.clone());
                }

                // Walk receiver: a `Const`, class-side `self`, or `self.class` used strictly
                // as receiver of an ordinary non-reflective method call does NOT escape.
                let unsafe_recv_method = matches!(
                    method.as_str(),
                    "allocate"
                        | "send"
                        | "public_send"
                        | "__send__"
                        | "method"
                        | "public_method"
                        | "instance_method"
                        | "singleton_method"
                        | "define_singleton_method"
                        | "class_eval"
                        | "module_eval"
                        | "instance_eval"
                        | "const_get"
                );
                let is_comparison = matches!(
                    method.as_str(),
                    "==" | "!=" | "===" | "is_a?" | "kind_of?" | "<" | "<=" | ">" | ">="
                );
                if let Some(r) = recv {
                    let is_safe_recv = !unsafe_recv_method
                        && match &*r.node {
                            ExprNode::Const { .. } | ExprNode::SelfRef => true,
                            ExprNode::Send { recv: Some(inner), method: m, args: a, block: None, .. }
                                if a.is_empty() && m.as_str() == "class" && matches!(&*inner.node, ExprNode::SelfRef) =>
                            {
                                true
                            }
                            _ => false,
                        };
                    if !is_safe_recv {
                        walk_expr(r, owner, escaping_leaves, literal_names, dynamic_methods);
                    }
                }
                for a in args {
                    if is_comparison && matches!(&*a.node, ExprNode::Const { .. }) {
                        continue;
                    }
                    walk_expr(a, owner, escaping_leaves, literal_names, dynamic_methods);
                }
                if let Some(b) = block {
                    walk_expr(b, owner, escaping_leaves, literal_names, dynamic_methods);
                }
                return;
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| {
            walk_expr(c, owner, escaping_leaves, literal_names, dynamic_methods);
        });
    }

    for_each_app_expr(app, &mut |owner, e| {
        walk_expr(e, owner, &mut escaping_leaves, &mut literal_names, &mut dynamic_methods);
    });

    let mut closed_classes = crate::det::HashSet::default();
    for lc in &app.library_classes {
        if lc.is_module {
            continue;
        }
        let name = lc.name.0.as_str();
        let leaf = name.rsplit("::").next().unwrap_or(name);
        if has_subclass.contains(name)
            || has_subclass.contains(leaf)
            || escaping_leaves.contains(leaf)
            || literal_names.contains(name)
            || literal_names.contains(leaf)
        {
            continue;
        }
        closed_classes.insert(lc.name.clone());
    }
    ClosedWorldFacts { closed_classes, dynamic_methods }
}

/// Extract the ivar name if `m` is a zero-arg reader returning `@ivar` directly.
fn simple_ivar_reader_name(m: &crate::dialect::MethodDef) -> Option<&Symbol> {
    if !m.params.is_empty() {
        return None;
    }
    match &*m.body.node {
        ExprNode::Ivar { name } => Some(name),
        ExprNode::Seq { exprs } if exprs.len() == 1 => match &*exprs[0].node {
            ExprNode::Ivar { name } => Some(name),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `e` may execute a `return` (including inside a conditional or executed block)
/// that exits the enclosing `initialize` before a later ivar assignment runs.
fn stmt_may_return(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Return { .. } => true,
        // Creating a lambda literal (`-> { return }`) does not execute its body, and
        // `return` inside a lambda exits the lambda rather than the enclosing `initialize`.
        ExprNode::Lambda { .. } => false,
        ExprNode::Send { recv, method, args, block, .. } => {
            if recv.as_ref().is_some_and(|r| stmt_may_return(r)) || args.iter().any(stmt_may_return) {
                return true;
            }
            // `lambda { return }` creates a lambda whose `return` never exits `initialize`;
            // any other block may be yielded and execute a non-local `return`.
            let is_lambda_ctor = recv.is_none() && method.as_str() == "lambda";
            if !is_lambda_ctor
                && let Some(blk) = block
            {
                return match &*blk.node {
                    ExprNode::Lambda { extra_params, body, .. } => {
                        extra_params
                            .iter()
                            .any(|p| p.default.as_ref().is_some_and(stmt_may_return))
                            || stmt_may_return(body)
                    }
                    _ => stmt_may_return(blk),
                };
            }
            false
        }
        _ => {
            let mut found = false;
            e.node.for_each_child(&mut |c| {
                if !found && stmt_may_return(c) {
                    found = true;
                }
            });
            found
        }
    }
}

/// Find `(ivar, assign_span)` if `initialize` unconditionally assigns `@ivar = param_name`
/// before any write to `param_name` or any possible early `return`.
fn initialize_assigned_ivar(init: &crate::dialect::MethodDef, param_name: &Symbol) -> Option<(Symbol, crate::span::Span)> {
    let stmts: &[Expr] = match &*init.body.node {
        ExprNode::Seq { exprs } => exprs.as_slice(),
        _ => std::slice::from_ref(&init.body),
    };
    for stmt in stmts {
        if let ExprNode::Assign { target: LValue::Ivar { name: ivar }, value } = &*stmt.node
            && matches!(&*value.node, ExprNode::Var { name, .. } if name == param_name)
        {
            return Some((ivar.clone(), stmt.span));
        }
        // Bail out if the param is mutated or control may exit before the assignment.
        let mut written = crate::det::HashSet::default();
        collect_written_locals(stmt, &mut written);
        if written.contains(param_name) || stmt_exits(stmt) || stmt_may_return(stmt) {
            return None;
        }
    }
    None
}

/// Provenance and monotonicity of a zero-arg class-object reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClassObjectReaderKind {
    /// Always evaluates to a non-nil class object.
    NonNil,
    /// Evaluates to a class object or `nil`, and once truthy is permanently non-nil
    /// (memoized into an `@ivar ||= ...` never written elsewhere, with no bypassing `return`).
    NilableStable,
    /// Evaluates to a class object or `nil`, but its inputs may change between calls.
    NilableVolatile,
}

fn body_has_return(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Return { .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| {
        if !found && body_has_return(c) {
            found = true;
        }
    });
    found
}

fn is_monotone_memo_ivar_body(body: &Expr, safe_memo_ivar: &dyn Fn(&Symbol, crate::span::Span) -> bool) -> bool {
    let inner = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    if let ExprNode::OpAssign { target: LValue::Ivar { name }, op: crate::expr::OpAssignOp::OrOr, .. } = &*inner.node {
        return safe_memo_ivar(name, inner.span) && !body_has_return(inner);
    }
    false
}

/// Compute both `class_object_readers` and `class_object_params` via a bounded
/// fixed-point combining:
/// 1. Private zero-arg class-object readers (including via `class_object_hash_readers`).
/// 2. Private method parameters proven at every in-class call site.
/// 3. Closed-world `.new(...)` -> `initialize` -> immutable `@ivar` -> `attr_reader`
///    and closed-world public class-side methods whose every app-wide call site passes
///    a proven non-nil class object.
#[allow(clippy::type_complexity)]
fn compute_class_object_provenance(
    app: &App,
    classes: &crate::det::HashMap<ClassId, ClassInfo>,
) -> (
    crate::det::HashMap<(ClassId, MethodReceiver, Symbol), ClassObjectReaderKind>,
    crate::det::HashSet<(ClassId, MethodReceiver, Symbol, usize)>,
) {
    use crate::dialect::MethodVisibility;
    let flags = ClassObjectOwnerFlags::from_app(app);
    let mut lc_by_name: crate::det::HashMap<&ClassId, Vec<&crate::dialect::LibraryClass>> = Default::default();
    for lc in &app.library_classes {
        lc_by_name.entry(&lc.name).or_default().push(lc);
    }
    let hash_readers = class_object_hash_readers(app, &lc_by_name, classes, flags);
    let closed_world = collect_closed_world_facts(app);

    let mut readers: crate::det::HashMap<(ClassId, MethodReceiver, Symbol), ClassObjectReaderKind> = Default::default();
    let empty = crate::det::HashMap::default();
    let empty_refl = crate::det::HashSet::default();
    for lc in &app.library_classes {
        let openings = lc_by_name.get(&lc.name).map_or(&[][..], Vec::as_slice);
        for m in lc.methods().filter(|m| m.visibility != MethodVisibility::Public && m.params.is_empty()) {
            let safe_memo = |ivar: &Symbol, span: crate::span::Span| !ivar_written_elsewhere(openings, m.receiver, ivar, span);
            let owner = Some((&lc.name, m.receiver));
            if let Some(tail_non_nil) =
                expr_class_provenance(&m.body, classes, flags, &empty, &empty_refl, &hash_readers, owner, Some(&safe_memo))
                && let Some(ret_non_nil) = explicit_returns_proven(&m.body, classes, flags, &hash_readers, owner, &safe_memo)
            {
                let kind = if tail_non_nil && ret_non_nil {
                    ClassObjectReaderKind::NonNil
                } else if is_monotone_memo_ivar_body(&m.body, &safe_memo) {
                    ClassObjectReaderKind::NilableStable
                } else {
                    ClassObjectReaderKind::NilableVolatile
                };
                readers.insert((lc.name.clone(), m.receiver, m.name.clone()), kind);
            }
        }
    }

    enum SiteMode<'a> {
        /// Private calls inside one `(class_id, receiver)` matching any target method in `targets`.
        Private {
            targets: &'a crate::det::HashSet<Symbol>,
            calls: crate::det::HashMap<Symbol, Vec<(Vec<bool>, bool)>>,
        },
        /// Single whole-app pass matching all closed-world `(target_class, target_method)` pairs at once.
        ClosedWorld {
            target_methods: &'a crate::det::HashSet<Symbol>,
            targets_set: &'a crate::det::HashSet<(ClassId, Symbol)>,
            targets_by_suffix: &'a crate::det::HashMap<(Symbol, String), Vec<ClassId>>,
            calls: crate::det::HashMap<(ClassId, Symbol), Vec<(Vec<bool>, bool)>>,
        },
    }

    struct SiteChecker<'a> {
        classes: &'a crate::det::HashMap<ClassId, ClassInfo>,
        readers: &'a crate::det::HashMap<(ClassId, MethodReceiver, Symbol), ClassObjectReaderKind>,
        stable_readers_by_owner: &'a crate::det::HashMap<(ClassId, MethodReceiver), Vec<Symbol>>,
        hash_readers: &'a crate::det::HashSet<(ClassId, MethodReceiver, Symbol)>,
        caller_owner: Option<(&'a ClassId, MethodReceiver)>,
        flags: ClassObjectOwnerFlags,
        mode: SiteMode<'a>,
    }

    impl<'a> SiteChecker<'a> {
        fn arg_provenance(
            &self,
            arg: &Expr,
            locals: &crate::det::HashMap<Symbol, bool>,
            refl_locals: &crate::det::HashSet<Symbol>,
            guarded: &crate::det::HashSet<Symbol>,
        ) -> Option<bool> {
            if let Some(non_nil) = expr_class_provenance(
                arg,
                self.classes,
                self.flags,
                locals,
                refl_locals,
                self.hash_readers,
                self.caller_owner,
                None,
            ) {
                return Some(non_nil);
            }
            if let Some((cid, side)) = self.caller_owner
                && let ExprNode::Send { recv: None, method, args, block: None, .. } = &*arg.node
                && args.is_empty()
                && let Some(&kind) = self.readers.get(&(cid.clone(), side, method.clone()))
            {
                return Some(match kind {
                    ClassObjectReaderKind::NonNil => true,
                    ClassObjectReaderKind::NilableStable => guarded.contains(method),
                    ClassObjectReaderKind::NilableVolatile => false,
                });
            }
            None
        }

        fn match_closed_targets(&self, recv: Option<&Expr>, method: &Symbol) -> Vec<ClassId> {
            let SiteMode::ClosedWorld { target_methods, targets_set, targets_by_suffix, .. } = &self.mode else {
                return Vec::new();
            };
            if !target_methods.contains(method) {
                return Vec::new();
            }
            let mut matched = Vec::new();
            match recv.map(|r| &*r.node) {
                None | Some(ExprNode::SelfRef) => {
                    if let Some((cid, MethodReceiver::Class)) = self.caller_owner
                        && targets_set.contains(&(cid.clone(), method.clone()))
                    {
                        matched.push(cid.clone());
                    }
                }
                Some(ExprNode::Send { recv: Some(r), method: m, args, block: None, .. })
                    if args.is_empty() && m.as_str() == "class" && matches!(&*r.node, ExprNode::SelfRef) =>
                {
                    if let Some((cid, MethodReceiver::Instance)) = self.caller_owner
                        && targets_set.contains(&(cid.clone(), method.clone()))
                    {
                        matched.push(cid.clone());
                    }
                }
                Some(ExprNode::Const { path }) => {
                    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
                    let full = const_path_string(path);
                    if full.is_empty() {
                        return matched;
                    }
                    let is_known = |cand: &str| {
                        matches!(cand, "Object" | "BasicObject" | "Module" | "Class")
                            || self.classes.contains_key(&ClassId(Symbol::from(cand)))
                    };
                    let mut any_lexical_known = is_known(&full);
                    let full_cid = ClassId(Symbol::from(full.as_str()));
                    if targets_set.contains(&(full_cid.clone(), method.clone())) {
                        matched.push(full_cid);
                    }
                    if !rooted && let Some((caller, _)) = self.caller_owner {
                        let mut prefix = caller.0.as_str();
                        loop {
                            let cand = format!("{prefix}::{full}");
                            if is_known(&cand) {
                                any_lexical_known = true;
                            }
                            let cand_cid = ClassId(Symbol::from(cand.as_str()));
                            if targets_set.contains(&(cand_cid.clone(), method.clone())) && !matched.contains(&cand_cid) {
                                matched.push(cand_cid);
                            }
                            let Some((parent, _)) = prefix.rsplit_once("::") else { break };
                            prefix = parent;
                        }
                    }
                    // Unresolved relative constant (e.g. `Lookup.query(...)` inside a class
                    // that `include`s `Catalog`): if no lexical prefix names a known class,
                    // conservatively match any target class ending in `::Lookup` so unproven
                    // arguments block certification.
                    if !rooted && !any_lexical_known && let Some(suffix_targets) = targets_by_suffix.get(&(method.clone(), full)) {
                        for cid in suffix_targets {
                            if !matched.contains(cid) {
                                matched.push(cid.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
            matched
        }

        fn visit(
            &mut self,
            e: &Expr,
            locals: &mut crate::det::HashMap<Symbol, bool>,
            refl_locals: &mut crate::det::HashSet<Symbol>,
            guarded: &mut crate::det::HashSet<Symbol>,
            written: &mut Vec<Symbol>,
        ) {
            match &*e.node {
                ExprNode::Seq { exprs } => {
                    for stmt in exprs {
                        self.visit(stmt, locals, refl_locals, guarded, written);
                    }
                }
                ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                    self.visit(value, locals, refl_locals, guarded, written);
                    written.push(name.clone());
                    match self.arg_provenance(value, locals, refl_locals, guarded) {
                        Some(non_nil) => {
                            locals.insert(name.clone(), non_nil);
                        }
                        None => {
                            locals.remove(name);
                        }
                    }
                    if is_reflection_expr(value, refl_locals, self.flags) {
                        refl_locals.insert(name.clone());
                    } else {
                        refl_locals.remove(name);
                    }
                }
                ExprNode::OpAssign { target: LValue::Var { name, .. }, value, .. } => {
                    self.visit(value, locals, refl_locals, guarded, written);
                    written.push(name.clone());
                    locals.remove(name);
                    refl_locals.remove(name);
                }
                ExprNode::MultiAssign { targets, value } => {
                    self.visit(value, locals, refl_locals, guarded, written);
                    for t in targets {
                        if let LValue::Var { name, .. } = t {
                            written.push(name.clone());
                            locals.remove(name);
                            refl_locals.remove(name);
                        }
                    }
                }
                ExprNode::If { cond, then_branch, else_branch } => {
                    let cond_mark = written.len();
                    self.visit(cond, locals, refl_locals, guarded, written);
                    let cond_written_end = written.len();
                    let mut then_locals = locals.clone();
                    let mut then_refl = refl_locals.clone();
                    let mut then_guarded = guarded.clone();
                    let mut else_locals = locals.clone();
                    let mut else_refl = refl_locals.clone();
                    let mut else_guarded = guarded.clone();
                    if let Some((cid, side)) = self.caller_owner
                        && let Some(stable_names) = self.stable_readers_by_owner.get(&(cid.clone(), side))
                    {
                        for m in stable_names {
                            if cond_guards_reader(cond, m, false) {
                                then_guarded.insert(m.clone());
                            }
                            if cond_guards_reader(cond, m, true) {
                                else_guarded.insert(m.clone());
                            }
                        }
                    }
                    for (var, &non_nil) in locals.iter() {
                        if !non_nil && !written[cond_mark..cond_written_end].contains(var) {
                            if cond_guards_local(cond, var, false) {
                                then_locals.insert(var.clone(), true);
                            }
                            if cond_guards_local(cond, var, true) {
                                else_locals.insert(var.clone(), true);
                            }
                        }
                    }
                    let branch_mark = written.len();
                    self.visit(then_branch, &mut then_locals, &mut then_refl, &mut then_guarded, written);
                    self.visit(else_branch, &mut else_locals, &mut else_refl, &mut else_guarded, written);
                    // Invalidate any local written inside either branch.
                    for w in &written[branch_mark..] {
                        locals.remove(w);
                        refl_locals.remove(w);
                    }
                    // Propagate dominating early-exit nil guards to subsequent statements.
                    let else_empty = matches!(&*else_branch.node, ExprNode::Lit { value: Literal::Nil })
                        || matches!(&*else_branch.node, ExprNode::Seq { exprs } if exprs.is_empty());
                    let then_empty = matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Nil })
                        || matches!(&*then_branch.node, ExprNode::Seq { exprs } if exprs.is_empty());
                    if stmt_exits(then_branch) && else_empty {
                        *guarded = else_guarded;
                        for (var, &non_nil) in &else_locals {
                            if non_nil && !written[branch_mark..].contains(var) && locals.contains_key(var) {
                                locals.insert(var.clone(), true);
                            }
                        }
                    } else if stmt_exits(else_branch) && then_empty {
                        *guarded = then_guarded;
                        for (var, &non_nil) in &then_locals {
                            if non_nil && !written[branch_mark..].contains(var) && locals.contains_key(var) {
                                locals.insert(var.clone(), true);
                            }
                        }
                    }
                }
                ExprNode::Send { recv, method, args, block, .. } => {
                    if let Some(r) = recv {
                        self.visit(r, locals, refl_locals, guarded, written);
                    }
                    let (is_priv_match, closed_matches) = match &self.mode {
                        SiteMode::Private { targets, .. } => (recv.is_none() && targets.contains(method), Vec::new()),
                        SiteMode::ClosedWorld { .. } => (false, self.match_closed_targets(recv.as_ref(), method)),
                    };
                    let any_match = is_priv_match || !closed_matches.is_empty();
                    let mut arg_flags: Vec<bool> = if any_match { Vec::with_capacity(args.len()) } else { Vec::new() };
                    let mut has_splat = false;
                    for a in args {
                        // Record each argument's provenance at its own evaluation point so
                        // a later argument's side effect (e.g. `f(k, k = String)`) cannot
                        // retroactively change an earlier argument's provenance.
                        self.visit(a, locals, refl_locals, guarded, written);
                        if any_match {
                            has_splat |= matches!(&*a.node, ExprNode::Splat { .. });
                            arg_flags.push(self.arg_provenance(a, locals, refl_locals, guarded) == Some(true));
                        }
                    }
                    if is_priv_match {
                        if let SiteMode::Private { calls, .. } = &mut self.mode {
                            calls.entry(method.clone()).or_default().push((arg_flags, has_splat));
                        }
                    } else if !closed_matches.is_empty()
                        && let SiteMode::ClosedWorld { calls, .. } = &mut self.mode
                    {
                        for cid in closed_matches {
                            calls
                                .entry((cid, method.clone()))
                                .or_default()
                                .push((arg_flags.clone(), has_splat));
                        }
                    }
                    if let Some(blk) = block {
                        let mark = written.len();
                        let mut blk_locals = locals.clone();
                        let mut blk_refl = refl_locals.clone();
                        let mut blk_guarded = guarded.clone();
                        if let ExprNode::Lambda { params, extra_params, body, .. } = &*blk.node {
                            for p in params.iter().chain(extra_params.iter().map(|p| &p.name)) {
                                blk_locals.remove(p);
                                blk_refl.remove(p);
                            }
                            let is_refl_iter = recv.as_ref().is_some_and(|r| {
                                matches!(&*r.node, ExprNode::Send { method: m, .. } if m.as_str() == "reflect_on_all_associations")
                            }) && matches!(
                                method.as_str(),
                                "each" | "map" | "collect" | "flat_map" | "filter_map" | "select" | "reject" | "find" | "detect"
                            );
                            if is_refl_iter && let Some(first_param) = params.first() {
                                blk_refl.insert(first_param.clone());
                            }
                            self.visit(body, &mut blk_locals, &mut blk_refl, &mut blk_guarded, written);
                            for w in &written[mark..] {
                                locals.remove(w);
                                refl_locals.remove(w);
                            }
                        } else {
                            self.visit(blk, &mut blk_locals, &mut blk_refl, &mut blk_guarded, written);
                            for w in &written[mark..] {
                                locals.remove(w);
                                refl_locals.remove(w);
                            }
                        }
                    }
                }
                ExprNode::Case { .. }
                | ExprNode::CaseMatch { .. }
                | ExprNode::While { .. }
                | ExprNode::BeginRescue { .. }
                | ExprNode::RescueModifier { .. }
                | ExprNode::Lambda { .. }
                | ExprNode::BoolOp { .. }
                | ExprNode::Let { .. } => {
                    let mark = written.len();
                    let mut sub_locals = locals.clone();
                    let mut sub_refl = refl_locals.clone();
                    let mut sub_guarded = guarded.clone();
                    e.node.for_each_child(&mut |c| {
                        self.visit(c, &mut sub_locals, &mut sub_refl, &mut sub_guarded, written);
                    });
                    for w in &written[mark..] {
                        locals.remove(w);
                        refl_locals.remove(w);
                    }
                }
                _ => {
                    e.node.for_each_child(&mut |c| {
                        self.visit(c, locals, refl_locals, guarded, written);
                    });
                }
            }
        }
    }

    // Pre-filter closed-world classes that actually participate in class-object flows
    // (contain at least one Module query) so large apps stay O(1) on cold classes.
    fn body_has_module_query_or_priv_call(lc: &crate::dialect::LibraryClass) -> bool {
        fn has_query(e: &Expr) -> bool {
            if let ExprNode::Send { method, .. } = &*e.node
                && crate::analyze::body::send::is_module_query(method)
            {
                return true;
            }
            let mut found = false;
            e.node.for_each_child(&mut |c| found |= has_query(c));
            found
        }
        lc.methods().any(|m| has_query(&m.body))
    }

    fn has_leading_required_positional(m: &crate::dialect::MethodDef) -> bool {
        m.params
            .first()
            .is_some_and(|p| !p.keyword && !p.rest && !p.from_keyword && p.default.is_none())
    }

    let custom_new_classes: crate::det::HashSet<&ClassId> = app
        .library_classes
        .iter()
        .filter(|lc| lc.methods().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "new"))
        .map(|lc| &lc.name)
        .collect();

    let closed_candidates: Vec<&crate::dialect::LibraryClass> = app
        .library_classes
        .iter()
        .filter(|lc| closed_world.closed_classes.contains(&lc.name) && body_has_module_query_or_priv_call(lc))
        .collect();

    let new_sym = Symbol::from("new");
    let mut init_targets: Vec<(&crate::dialect::LibraryClass, &crate::dialect::MethodDef)> = Vec::new();
    let mut class_method_targets: Vec<(&crate::dialect::LibraryClass, &crate::dialect::MethodDef)> = Vec::new();
    let mut closed_target_methods: crate::det::HashSet<Symbol> = Default::default();
    let mut closed_targets_set: crate::det::HashSet<(ClassId, Symbol)> = Default::default();
    let mut closed_targets_by_suffix: crate::det::HashMap<(Symbol, String), Vec<ClassId>> = Default::default();

    let mut register_closed_target = |cid: &ClassId, method: &Symbol| {
        if closed_targets_set.insert((cid.clone(), method.clone())) {
            closed_target_methods.insert(method.clone());
            let mut rest = cid.0.as_str();
            while let Some((_, suffix)) = rest.split_once("::") {
                closed_targets_by_suffix
                    .entry((method.clone(), suffix.to_string()))
                    .or_default()
                    .push(cid.clone());
                rest = suffix;
            }
        }
    };

    for lc in &closed_candidates {
        if !custom_new_classes.contains(&lc.name)
            && let Some(init) = lc.methods().find(|m| {
                m.receiver == MethodReceiver::Instance
                    && m.name.as_str() == "initialize"
                    && has_leading_required_positional(m)
            })
        {
            init_targets.push((lc, init));
            register_closed_target(&lc.name, &new_sym);
        }
        for m in lc.methods().filter(|m| {
            m.receiver == MethodReceiver::Class
                && m.visibility == MethodVisibility::Public
                && has_leading_required_positional(m)
                && !closed_world.dynamic_methods.contains(&m.name)
        }) {
            class_method_targets.push((lc, m));
            register_closed_target(&lc.name, &m.name);
        }
    }

    let mut out: crate::det::HashSet<(ClassId, MethodReceiver, Symbol, usize)> = Default::default();
    let mut written_buf: Vec<Symbol> = Vec::new();

    for _ in 0..8 {
        let before_params = out.len();
        let before_readers = readers.len();

        let mut stable_readers_by_owner: crate::det::HashMap<(ClassId, MethodReceiver), Vec<Symbol>> = Default::default();
        for ((cid, side, name), &kind) in &readers {
            if kind == ClassObjectReaderKind::NilableStable {
                stable_readers_by_owner.entry((cid.clone(), *side)).or_default().push(name.clone());
            }
        }

        // (A) Private methods called within the same class — one pass per `(lc, side)`.
        for lc in &app.library_classes {
            for side in [MethodReceiver::Instance, MethodReceiver::Class] {
                let priv_methods: Vec<_> = lc
                    .methods()
                    .filter(|m| {
                        m.receiver == side
                            && m.visibility != MethodVisibility::Public
                            && has_leading_required_positional(m)
                    })
                    .collect();
                if priv_methods.is_empty() {
                    continue;
                }
                let targets: crate::det::HashSet<Symbol> = priv_methods.iter().map(|m| m.name.clone()).collect();
                let mut checker = SiteChecker {
                    classes,
                    readers: &readers,
                    stable_readers_by_owner: &stable_readers_by_owner,
                    hash_readers: &hash_readers,
                    caller_owner: Some((&lc.name, side)),
                    flags,
                    mode: SiteMode::Private {
                        targets: &targets,
                        calls: Default::default(),
                    },
                };
                for caller in lc.methods().filter(|c| c.receiver == side) {
                    let mut locals: crate::det::HashMap<Symbol, bool> = crate::det::HashMap::default();
                    for (pi, cp) in caller.params.iter().enumerate() {
                        if out.contains(&(lc.name.clone(), caller.receiver, caller.name.clone(), pi)) {
                            locals.insert(cp.name.clone(), true);
                        }
                    }
                    let mut refl_locals = crate::det::HashSet::default();
                    let mut guarded = crate::det::HashSet::default();
                    written_buf.clear();
                    checker.visit(&caller.body, &mut locals, &mut refl_locals, &mut guarded, &mut written_buf);
                }
                let SiteMode::Private { calls: calls_by_method, .. } = checker.mode else {
                    continue;
                };
                for m in priv_methods {
                    let Some(calls) = calls_by_method.get(&m.name) else { continue };
                    if calls.is_empty() {
                        continue;
                    }
                    for (i, param) in m.params.iter().enumerate() {
                        if param.keyword || param.rest || param.from_keyword || param.default.is_some() {
                            break;
                        }
                        if out.contains(&(lc.name.clone(), m.receiver, m.name.clone(), i)) {
                            continue;
                        }
                        if calls
                            .iter()
                            .all(|(arg_flags, has_splat)| !has_splat && arg_flags.get(i).copied() == Some(true))
                        {
                            out.insert((lc.name.clone(), m.receiver, m.name.clone(), i));
                        }
                    }
                }
            }
        }

        // (B) Closed-world `.new(...)` -> `initialize` and closed-world public class-side methods:
        // ONE single whole-app AST pass collecting call sites for all targets simultaneously.
        if !closed_targets_set.is_empty() {
            let mut checker = SiteChecker {
                classes,
                readers: &readers,
                stable_readers_by_owner: &stable_readers_by_owner,
                hash_readers: &hash_readers,
                caller_owner: None,
                flags,
                mode: SiteMode::ClosedWorld {
                    target_methods: &closed_target_methods,
                    targets_set: &closed_targets_set,
                    targets_by_suffix: &closed_targets_by_suffix,
                    calls: Default::default(),
                },
            };
            for_each_app_expr(app, &mut |owner, e| {
                checker.caller_owner = owner;
                let mut locals = crate::det::HashMap::default();
                let mut refl_locals = crate::det::HashSet::default();
                let mut guarded = crate::det::HashSet::default();
                written_buf.clear();
                checker.visit(e, &mut locals, &mut refl_locals, &mut guarded, &mut written_buf);
            });
            let SiteMode::ClosedWorld { calls: closed_calls, .. } = checker.mode else {
                unreachable!()
            };

            for &(lc, init) in &init_targets {
                let Some(calls) = closed_calls.get(&(lc.name.clone(), new_sym.clone())) else {
                    continue;
                };
                if calls.is_empty() {
                    continue;
                }
                let openings = lc_by_name.get(&lc.name).map_or(&[][..], Vec::as_slice);
                for (i, param) in init.params.iter().enumerate() {
                    if param.keyword || param.rest || param.from_keyword || param.default.is_some() {
                        break;
                    }
                    if calls
                        .iter()
                        .all(|(arg_flags, has_splat)| !has_splat && arg_flags.get(i).copied() == Some(true))
                    {
                        out.insert((lc.name.clone(), MethodReceiver::Instance, init.name.clone(), i));
                        // Propagate immutable `@ivar = param` into zero-arg ivar readers on `lc`.
                        if let Some((ivar, assign_span)) = initialize_assigned_ivar(init, &param.name)
                            && !ivar_written_elsewhere(openings, MethodReceiver::Instance, &ivar, assign_span)
                        {
                            for reader in lc.methods().filter(|m| m.receiver == MethodReceiver::Instance) {
                                if simple_ivar_reader_name(reader) == Some(&ivar) {
                                    readers.insert(
                                        (lc.name.clone(), MethodReceiver::Instance, reader.name.clone()),
                                        ClassObjectReaderKind::NonNil,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            for &(lc, m) in &class_method_targets {
                let Some(calls) = closed_calls.get(&(lc.name.clone(), m.name.clone())) else {
                    continue;
                };
                if calls.is_empty() {
                    continue;
                }
                for (i, param) in m.params.iter().enumerate() {
                    if param.keyword || param.rest || param.from_keyword || param.default.is_some() {
                        break;
                    }
                    if out.contains(&(lc.name.clone(), MethodReceiver::Class, m.name.clone(), i)) {
                        continue;
                    }
                    if calls
                        .iter()
                        .all(|(arg_flags, has_splat)| !has_splat && arg_flags.get(i).copied() == Some(true))
                    {
                        out.insert((lc.name.clone(), MethodReceiver::Class, m.name.clone(), i));
                    }
                }
            }
        }

        if out.len() == before_params && readers.len() == before_readers {
            break;
        }
    }

    (readers, out)
}

fn class_ivar_writes(app: &App) -> Option<ClassIvarWrites> {
    fn walk(e: &Expr, out: &mut BTreeSet<Symbol>, dynamic: &mut bool) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Ivar { name }, .. } | ExprNode::OpAssign { target: LValue::Ivar { name }, .. } => {
                out.insert(name.clone());
            }
            ExprNode::MultiAssign { targets, .. } => {
                out.extend(targets.iter().filter_map(|t| match t {
                    LValue::Ivar { name } => Some(name.clone()),
                    _ => None,
                }));
            }
            ExprNode::Send { method, args, .. } if method.as_str() == "instance_variable_set" => match args.first().map(|a| &*a.node) {
                Some(ExprNode::Lit { value: Literal::Str { value } }) => {
                    out.insert(Symbol::from(value.trim_start_matches('@')));
                }
                Some(ExprNode::Lit { value: Literal::Sym { value } }) => {
                    out.insert(Symbol::from(value.as_str().trim_start_matches('@')));
                }
                _ => *dynamic = true,
            },
            ExprNode::Send { method, args, .. } if matches!(method.as_str(), "attr_writer" | "attr_accessor") => {
                out.extend(args.iter().filter_map(|a| match &*a.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                    _ => None,
                }));
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out, dynamic));
    }
    let mut classes: HashMap<ClassId, ClassIvarEntry> = HashMap::default();
    let mut modules = BTreeSet::new();
    let mut dynamic_modules = BTreeSet::new();
    for lc in &app.library_classes {
        if lc.is_module {
            let mut dynamic = false;
            for m in lc.methods() {
                walk(&m.body, &mut modules, &mut dynamic);
            }
            if dynamic {
                dynamic_modules.insert(lc.name.clone());
            }
            continue;
        }
        let entry = classes.entry(lc.name.clone()).or_default();
        entry.parent = entry.parent.clone().or_else(|| lc.parent.clone());
        entry.mixins.extend(lc.includes().cloned());
        let mut dynamic = false;
        for m in lc.methods() {
            let side = if m.receiver == crate::dialect::MethodReceiver::Class { &mut entry.class } else { &mut entry.instance };
            walk(&m.body, side, &mut dynamic);
        }
        for e in lc.calls().chain(lc.ran.variables()).chain(lc.constants().map(|(_, v)| v)) {
            walk(e, &mut entry.class, &mut dynamic);
        }
        entry.any |= dynamic;
    }
    for model in &app.models {
        let entry = classes.entry(model.name.clone()).or_default();
        entry.parent = entry.parent.clone().or_else(|| model.parent.clone());
        let mut dynamic = false;
        for item in &model.body {
            match item {
                crate::dialect::ModelBodyItem::Method { method: m, .. } => {
                    let side = if m.receiver == crate::dialect::MethodReceiver::Class { &mut entry.class } else { &mut entry.instance };
                    walk(&m.body, side, &mut dynamic);
                }
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
                    walk(expr, &mut entry.class, &mut dynamic);
                    if let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
                        && matches!(method.as_str(), "include" | "extend" | "prepend")
                    {
                        entry.mixins.extend(args.iter().filter_map(|a| match &*a.node {
                            ExprNode::Const { path } => Some(ClassId(Symbol::from(
                                path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::"),
                            ))),
                            _ => None,
                        }));
                    }
                }
                _ => {}
            }
        }
        entry.any |= dynamic;
    }
    for (model, m) in &app.macro_includes {
        classes.entry(model.clone()).or_default().mixins.push(m.clone());
    }
    let mut children: HashMap<ClassId, Vec<ClassId>> = HashMap::default();
    for (c, e) in &classes {
        if let Some(p) = &e.parent {
            children.entry(p.clone()).or_default().push(c.clone());
        }
    }
    Some(ClassIvarWrites { classes, modules, dynamic_modules, children })
}

fn collect_ivar_reads(e: &Expr, out: &mut BTreeSet<Symbol>) {
    if let ExprNode::Ivar { name } = &*e.node {
        out.insert(name.clone());
    }
    e.node.for_each_child(&mut |c| collect_ivar_reads(c, out));
}

fn record_render_edges(
    render_edges: &mut HashMap<Symbol, Vec<Symbol>>,
    view: &Symbol,
    targets: Vec<Symbol>,
) {
    let entry = render_edges.entry(view.clone()).or_default();
    for t in targets {
        if !entry.contains(&t) {
            entry.push(t);
        }
    }
}

/// A scope body whose tail is a call to a MATERIALIZING sibling scope
/// on a relation chain rooted at this model — `before(m).last_page` —
/// answers that sibling's seed. The receiver check is the same
/// `body_tail_yields_relation` the other classifiers use.
fn scope_tail_materializing_sibling(
    body: &Expr,
    model_id: &ClassId,
    scope_names: &crate::det::HashSet<Symbol>,
    materializing: &HashMap<Symbol, Ty>,
) -> Option<Ty> {
    let tail = match &*body.node {
        ExprNode::Seq { exprs } => exprs.last()?,
        _ => body,
    };
    let ExprNode::Send { recv, method, block: None, .. } = &*tail.node else {
        return None;
    };
    let seed = materializing.get(method)?;
    let rooted_here = match recv {
        None => true,
        Some(r) => matches!(&*r.node, ExprNode::SelfRef)
            || body_tail_yields_relation(r, model_id, scope_names),
    };
    rooted_here.then(|| seed.clone())
}

/// Does `start` descend from `ActiveRecord::Base`?
///
/// `app/models` is a directory, not a type: a class in it is an
/// ActiveRecord model only if it says so by inheritance. Rails' own
/// convention is the whole signal — `ApplicationRecord <
/// ActiveRecord::Base`, and every model under it.
///
/// Conservative in both unknown directions, because a false negative
/// deletes a real model's entire query surface while a false positive
/// only restores today's behavior: an ancestor this map doesn't know
/// (a gem base class) answers YES, and so does a chain long enough to
/// hit the depth cap. Only a chain that terminates in a class with no
/// superclass at all — `class Search`, `class Opengraph::Location` —
/// answers NO.
pub(super) fn descends_from_active_record(
    start: &ClassId,
    parents: &HashMap<&ClassId, Option<&ClassId>>,
) -> bool {
    let mut current = start;
    for _ in 0..32 {
        let Some(parent) = parents.get(current) else {
            // Unmodeled ancestor — can't prove it isn't AR.
            return true;
        };
        let Some(parent) = parent else {
            // A class with no superclass. Not a model.
            return false;
        };
        if matches!(parent.0.as_str(), "ActiveRecord::Base" | "ApplicationRecord") {
            return true;
        }
        current = parent;
    }
    true
}

/// Whether `ty` is what the catalog gives `owner`'s class method `name`.
fn is_class_catalog_seed(owner: &ClassId, name: &Symbol, ty: &Ty) -> bool {
    crate::catalog::AR_CATALOG.iter().any(|entry| {
        entry.receiver == crate::catalog::ReceiverContext::Class
            && entry.name == name.as_str()
            && entry.return_kind.is_some_and(|kind| instantiate_return_kind(kind, owner) == *ty)
    })
}

/// Instantiate a catalog [`crate::catalog::ReturnKind`] against a
/// concrete model class. Shared between the per-model registry seeding
/// in `with_adapter` (Class/Instance receiver contexts, where `self_id`
/// is the model being seeded) and Relation-receiver dispatch in
/// `body/send.rs` (where "Self" denotes the relation's *element* model
/// — `Relation { of }`'s `of`).
pub(crate) fn instantiate_return_kind(
    kind: crate::catalog::ReturnKind,
    self_id: &ClassId,
) -> Ty {
    use crate::catalog::ReturnKind;
    let self_ty = || Ty::Class { id: self_id.clone(), args: vec![].into() };
    match kind {
        ReturnKind::SelfType => self_ty(),
        ReturnKind::ArrayOfSelf => Ty::Array { elem: std::sync::Arc::new(self_ty()) },
        ReturnKind::SelfOrNil => Ty::Union { variants: vec![self_ty(), Ty::Nil].into() },
        ReturnKind::Int => Ty::Int,
        ReturnKind::IntOrNil => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        ReturnKind::Bool => Ty::Bool,
        ReturnKind::BoolOrNil => Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() },
        ReturnKind::HashStrUntyped => Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(Ty::Untyped),
        },
        ReturnKind::ArrayOfSym => Ty::Array { elem: std::sync::Arc::new(Ty::Sym) },
        ReturnKind::Str => Ty::Str,
        ReturnKind::StrOrNil => Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        ReturnKind::ClassRef(path) => Ty::Class {
            id: ClassId(Symbol::from(path)),
            args: vec![].into(),
        },
        ReturnKind::RelationOfSelf => Ty::Relation { of: self_id.clone() },
        ReturnKind::ArrayOfInt => Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        ReturnKind::ArrayOfUntyped => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        ReturnKind::Untyped => Ty::Untyped,
    }
}

pub(crate) fn before_filter_applies(filter: &Filter, action_name: &Symbol) -> bool {
    if !filter.only.is_empty() {
        return filter.only.contains(action_name);
    }
    if !filter.except.is_empty() {
        return !filter.except.contains(action_name);
    }
    true
}

/// Merge ivar bindings from every before/around filter that applies to
/// this action, looking up each filter's `target` in the pre-computed
/// per-action bindings table. Later filters overwrite earlier ones on
/// conflicting keys — matches Rails' "last-registered wins" when the
/// same ivar is set by multiple callbacks. The chain carries all filter
/// kinds (for `App::controller_resolutions`); only Before/Around run
/// ahead of the action and contribute ivars here.
/// Cap on the number of call-chain hops [`collect_transitive_filter_ivars`]
/// will follow from a filter's target method. Four hops covers every
/// filter → helper → helper → helper chain seen in practice — Procore's
/// `authorize` → `set_variables_in_authorize!` → `set_project_variables!`
/// → `@project = ...` is two hops from the filter target, and
/// `set_project_variables!` → `set_provider_variables!` → `@domain =
/// ...` a third — while still bounding the walk against a runaway or
/// accidentally-cyclic call graph. A chain longer than the cap simply
/// stays unresolved past the cut, same as today's zero-hop behavior.
const MAX_FILTER_CALL_DEPTH: usize = 4;

/// Ivar writes reachable from `expr` (a filter target's own body, or a
/// method it transitively calls) by following every receiverless
/// self-call (`foo`, `self.foo`, `foo(args)`) into its resolved body,
/// recursively, up to `depth` hops. `bodies` is the flat method-name →
/// typed-body table built in `run_typing_passes` as `chained_bodies` —
/// the same resolution order dispatch itself uses: the controller's own
/// methods, its ancestors (nearest first), and every directly or
/// transitively mixed-in concern.
///
/// This is may-write semantics — the same kind the direct (non-
/// transitive) filter-body seeding in [`extract_ivar_assignments`]
/// already performs within ONE method body (union whatever every
/// branch writes; never evaluate which branch actually runs) — carried
/// across call boundaries instead of stopping at them:
///
///   - A call reached unconditionally (the top level of a `Seq`, or
///     every alternative of a branching construct) contributes its
///     callee's writes as-is, unioned with whatever else is reachable.
///   - A call reached on only SOME alternative of an `If`/`Case`/
///     `BoolOp`/loop/rescue (the other alternative(s) don't reach an
///     equivalent write) contributes its writes with a `Ty::Nil` arm
///     unioned in for the alternatives that don't write it — see
///     [`merge_alternative_branches`]. This is what turns Procore's
///     `@project` (written only on the `if self.class.project_area?`
///     arm of `set_variables_in_authorize!`, with `company_area?` /
///     `super_area?` / an `else` that logs and returns) into
///     `Project?` rather than a false unconditional `Project`: the
///     union of "`Project` on one arm" and "nothing on the other
///     three" is nilable, not `Project`. That is strictly better than
///     today's `ivar_unresolved` on `@project` and does not misreport
///     the one case that matters (a caller that reads `@project`
///     without a nil check on a path where it truly is always set
///     still gets `Project?`, a conservative widening, never a false
///     `Project` that would hide a real nil).
///   - Class-side predicates on the controller's own class
///     (`self.class.project_area?`, `self.class.company_area?`, ...)
///     and conditions behind feature flags or other calls this
///     analyzer can't evaluate (`unless feature_active?(...)`) are
///     NEVER evaluated for their value — this function only ever reads
///     a branching node's *branches*, not its condition's truthiness,
///     so "both/every arm may run" falls out automatically rather than
///     needing a special case per condition shape.
///
/// `visited` is the current call STACK (pushed on entry to a callee,
/// popped on return), not a global "ever seen" set: a diamond-shaped
/// call graph (two different callees that both reach a common helper)
/// still gets that helper's contribution on both paths; only a genuine
/// cycle (mutual or self-recursion) is cut off, with the depth cap as
/// the backstop for a long-but-non-cyclic chain.
fn collect_transitive_filter_ivars(
    expr: &Expr,
    bodies: &HashMap<Symbol, &Expr>,
    depth: usize,
    visited: &mut BTreeSet<Symbol>,
    own: bool,
) -> HashMap<Symbol, Ty> {
    if depth == 0 {
        return HashMap::default();
    }
    match &*expr.node {
        ExprNode::Seq { exprs } => {
            let mut out = HashMap::default();
            for e in exprs {
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(e, bodies, depth, visited, own));
            }
            out
        }
        // The condition is never evaluated (see doc above) — only
        // walked for calls of its own (`unless feature_active?(...)`
        // is itself a receiverless call, followed like any other).
        // `then_branch`/`else_branch` are alternatives: Ruby's `if`
        // with no `else` types the missing branch as a Nil-producing
        // no-op, which `merge_alternative_branches` needs as an
        // explicit empty contribution to make an only-one-arm write
        // nilable — it's already exactly that shape here because
        // `else_branch` is a literal `nil` expression when the source
        // omitted one, and walking it yields `{}`.
        ExprNode::If { cond, then_branch, else_branch } => {
            let mut out = collect_transitive_filter_ivars(cond, bodies, depth, visited, own);
            let branches = vec![
                collect_transitive_filter_ivars(then_branch, bodies, depth, visited, own),
                collect_transitive_filter_ivars(else_branch, bodies, depth, visited, own),
            ];
            union_ivar_maps(&mut out, merge_alternative_branches(branches));
            out
        }
        ExprNode::Case { scrutinee, arms } => {
            let mut out = collect_transitive_filter_ivars(scrutinee, bodies, depth, visited, own);
            let mut branches: Vec<HashMap<Symbol, Ty>> = arms
                .iter()
                .map(|arm| collect_transitive_filter_ivars(&arm.body, bodies, depth, visited, own))
                .collect();
            // No `when`/pattern may match — Ruby's `case` with nothing
            // matching (and no `else`) evaluates to nil — so an
            // implicit empty alternative is added even when every
            // explicit arm agrees, otherwise an exhaustive-looking
            // `case` would wrongly type as non-nilable.
            branches.push(HashMap::default());
            union_ivar_maps(&mut out, merge_alternative_branches(branches));
            out
        }
        ExprNode::BoolOp { left, right, .. } => {
            let mut out = collect_transitive_filter_ivars(left, bodies, depth, visited, own);
            let right_out = collect_transitive_filter_ivars(right, bodies, depth, visited, own);
            // `right` only evaluates if `left` doesn't short-circuit
            // the operator — may-not-run, same treatment as an `If`
            // with no `else`.
            union_ivar_maps(&mut out, merge_alternative_branches(vec![right_out, HashMap::default()]));
            out
        }
        ExprNode::While { cond, body, .. } => {
            let mut out = collect_transitive_filter_ivars(cond, bodies, depth, visited, own);
            let body_out = collect_transitive_filter_ivars(body, bodies, depth, visited, own);
            // The body may run zero times.
            union_ivar_maps(&mut out, merge_alternative_branches(vec![body_out, HashMap::default()]));
            out
        }
        ExprNode::RescueModifier { expr: e, fallback } => {
            let mut out = collect_transitive_filter_ivars(e, bodies, depth, visited, own);
            let fb = collect_transitive_filter_ivars(fallback, bodies, depth, visited, own);
            union_ivar_maps(&mut out, merge_alternative_branches(vec![fb, HashMap::default()]));
            out
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            let mut out = collect_transitive_filter_ivars(body, bodies, depth, visited, own);
            let mut alt: Vec<HashMap<Symbol, Ty>> = rescues
                .iter()
                .map(|r| collect_transitive_filter_ivars(&r.body, bodies, depth, visited, own))
                .collect();
            alt.push(HashMap::default()); // no rescue triggers
            union_ivar_maps(&mut out, merge_alternative_branches(alt));
            if let Some(e) = else_branch {
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(e, bodies, depth, visited, own));
            }
            if let Some(e) = ensure {
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(e, bodies, depth, visited, own));
            }
            out
        }
        // The call-following core: a receiverless send (`foo`,
        // `foo(args)`) or an explicit-self send (`self.foo`) resolves
        // against `bodies` exactly like `authorize` → `set_variables_
        // in_authorize!` in the doc comment above. Any other receiver
        // (`@provider.tools`, `Project.find(...)`) is not followed —
        // only OWN-class dispatch is in scope here — but is still
        // walked structurally so a self-call buried in its receiver,
        // args, or block is still found.
        ExprNode::Send { recv, method, args, block, .. } => {
            let mut out = HashMap::default();
            let is_self_call = match recv {
                None => true,
                Some(r) => matches!(&*r.node, ExprNode::SelfRef),
            };
            if is_self_call {
                if let Some(callee_body) = bodies.get(method) {
                    if visited.insert(method.clone()) {
                        // One recursive call finds BOTH the callee's own
                        // direct writes and whatever it further calls —
                        // the Assign/OpAssign/MultiAssign arms below
                        // record a direct write with the same
                        // branch-aware nilability as everything else in
                        // this function. Do not swap this for a plain
                        // `extract_ivar_assignments(callee_body, ..)`:
                        // that function's own `If`/`Case` arms union
                        // every branch's writes WITHOUT a Nil arm for
                        // "this branch didn't write it" (correct for
                        // its existing direct, single-body callers,
                        // which never needed that distinction) — using
                        // it here silently discarded the nilability
                        // this function exists to add, which is exactly
                        // how `set_variables_in_authorize!`'s `@project`
                        // (real one arm of an if/elsif/elsif/else) was
                        // first observed coming out as non-nilable
                        // `Project` instead of `Project?`.
                        union_ivar_maps(
                            &mut out,
                            collect_transitive_filter_ivars(
                                callee_body,
                                bodies,
                                depth - 1,
                                visited,
                                false,
                            ),
                        );
                        visited.remove(method);
                    }
                }
            }
            if let Some(r) = recv {
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(r, bodies, depth, visited, own));
            }
            for a in args {
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(a, bodies, depth, visited, own));
            }
            if let Some(b) = block {
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(b, bodies, depth, visited, own));
            }
            out
        }
        ExprNode::Lambda { body, .. } => collect_transitive_filter_ivars(body, bodies, depth, visited, own),
        ExprNode::Let { value, body, .. } => {
            let mut out = collect_transitive_filter_ivars(value, bodies, depth, visited, own);
            union_ivar_maps(&mut out, collect_transitive_filter_ivars(body, bodies, depth, visited, own));
            out
        }
        ExprNode::Return { value } | ExprNode::Raise { value } => {
            collect_transitive_filter_ivars(value, bodies, depth, visited, own)
        }
        // A direct ivar write, recorded the same way
        // `extract_ivar_assignments` records one — from `value.ty`,
        // unioned with anything already known for that name — except
        // this arm sits inside the branch-aware walk above, so a write
        // that only some `If`/`Case` alternatives reach still gets its
        // Nil arm from `merge_alternative_branches` at the enclosing
        // branch node, not lost the way going through
        // `extract_ivar_assignments` on the whole callee body would.
        ExprNode::Assign { target: LValue::Ivar { name }, value }
        | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } => {
            let mut out = collect_transitive_filter_ivars(value, bodies, depth, visited, own);
            if !own {
                // A class object stored is the class, as `walk_ivar_assignments` records the same write.
                // Skip open (`Ty::Var` / `Ty::Bottom`) values from Pass A so a
                // transitive filter harvest never records unresolved placeholders
                // that would shadow concrete Pass-B types.
                if let Some(ty) = value
                    .ty
                    .clone()
                    .map(|t| class_object_arg_ty(value, t))
                    .filter(|t| !t.is_open())
                {
                    union_ivar_maps(&mut out, HashMap::from_iter([(name.clone(), ty)]));
                }
            }
            out
        }
        // `@a, @b = expr` — same per-position typing
        // `extract_ivar_assignments` uses for the non-transitive case.
        ExprNode::MultiAssign { targets, value } => {
            let mut out = collect_transitive_filter_ivars(value, bodies, depth, visited, own);
            for (i, target) in targets.iter().enumerate() {
                if let (LValue::Ivar { name }, false) = (target, own) {
                    if let Some(ty) = body::multiassign_target_ty(value, i).filter(|t| !t.is_open()) {
                        union_ivar_maps(&mut out, HashMap::from_iter([(name.clone(), ty)]));
                    }
                }
            }
            out
        }
        // Any other assignment target (local var, constant, attribute,
        // `@hash[k] = v` index write). Only the RHS/index can hide a
        // further call or a nested ivar write; the target itself
        // contributes nothing here (the Hash-value-widening
        // `extract_ivar_assignments` does for `@hash[k] = v` is a
        // refinement this transitive walk doesn't attempt — out of
        // scope for the filter-chain gap this function targets).
        ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
            let mut out = collect_transitive_filter_ivars(value, bodies, depth, visited, own);
            if let LValue::Index { recv, index } = target {
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(recv, bodies, depth, visited, own));
                union_ivar_maps(&mut out, collect_transitive_filter_ivars(index, bodies, depth, visited, own));
            }
            out
        }
        _ => HashMap::default(),
    }
}

/// Union `incoming` into `out`, joining any overlapping key with
/// [`union_of`] (accumulate, matching `extract_ivar_assignments`'s
/// treatment of repeated writes — never last-write-wins).
fn union_ivar_maps(out: &mut HashMap<Symbol, Ty>, incoming: HashMap<Symbol, Ty>) {
    for (k, v) in incoming {
        let merged = match out.remove(&k) {
            Some(prev) => crate::analyze::body::union_of(prev, v),
            None => v,
        };
        out.insert(k, merged);
    }
}

/// Merge mutually-exclusive branch contributions (the arms of an `if`/
/// `case`/loop/rescue): a key written on every branch keeps the union
/// of its per-branch types; a key written on only SOME branches gets
/// `Ty::Nil` unioned in for the branches that don't write it, because
/// only one alternative actually runs at request time and it might be
/// one of the ones that doesn't. `union_of(_, Ty::Nil)` widens whatever
/// the other branches contributed into a nilable union.
fn merge_alternative_branches(branches: Vec<HashMap<Symbol, Ty>>) -> HashMap<Symbol, Ty> {
    let mut keys: BTreeSet<Symbol> = BTreeSet::new();
    for b in &branches {
        keys.extend(b.keys().cloned());
    }
    let mut out = HashMap::default();
    for k in keys {
        let mut ty: Option<Ty> = None;
        for b in &branches {
            let contribution = b.get(&k).cloned().unwrap_or(Ty::Nil);
            ty = Some(match ty {
                Some(prev) => crate::analyze::body::union_of(prev, contribution),
                None => contribution,
            });
        }
        if let Some(t) = ty {
            out.insert(k, t);
        }
    }
    out
}

fn merged_before_seed(
    chained_filters: &[(Filter, ClassId, ClassId)],
    action_name: &Symbol,
    action_bindings: &HashMap<Symbol, HashMap<Symbol, Ty>>,
) -> HashMap<Symbol, Ty> {
    let mut seed: HashMap<Symbol, Ty> = HashMap::default();
    for (filter, _, _) in chained_filters {
        if !matches!(filter.kind, FilterKind::Before | FilterKind::Around) {
            continue;
        }
        if before_filter_applies(filter, action_name) {
            if let Some(fivars) = action_bindings.get(&filter.target) {
                for (k, v) in fivars {
                    seed.insert(k.clone(), v.clone());
                }
            }
        }
    }
    seed
}

/// The filter ivars an action's view starts from, replayed in the order
/// Rails runs the chain. A filter that runs at its declared position and
/// always assigns the ivar replaces what earlier filters wrote; behind a
/// runtime `if:`/`unless:`, even one ingest could not read
/// ([`Filter::unread_guard`]), it joins them, since it may not run.
/// `only:`/`except:` are decided per action by [`before_filter_applies`].
/// The replay cannot place any other write: an around callback's (it may
/// follow `yield`), one in a filter prepended or named again later (by a
/// skip or a second declaration), one the body may skip, or one with no
/// shape. An ivar with such a write after its replayed value, and no
/// guaranteed write after that, keeps its first writer, the rule before
/// this replay.
fn view_filter_seed(
    chained_filters: &[(Filter, ClassId, ClassId)],
    action_name: &Symbol,
    bindings: &HashMap<Symbol, HashMap<Symbol, Ty>>,
    bodies: &HashMap<Symbol, &Expr>,
) -> HashMap<Symbol, Ty> {
    // Scope is deliberately stricter here than the shared action/IDE
    // helper: an empty `only:` applies nowhere, and `except:` also wins
    // when an action appears in `only:`.
    let applies = |f: &Filter| {
        (!(f.only_present || !f.only.is_empty()) || f.only.contains(action_name))
            && !f.except.contains(action_name)
    };
    let responds = |f: &Filter| {
        bodies.get(&f.target).is_some_and(|body| callback_may_respond(body))
            || f.block.as_ref().is_some_and(callback_may_respond)
    };
    let mut legacy_first: HashMap<Symbol, Ty> = HashMap::default();
    for (f, _, _) in chained_filters {
        if matches!(f.kind, FilterKind::Before | FilterKind::Around)
            && before_filter_applies(f, action_name)
            && let Some(ivars) = bindings.get(&f.target)
        {
            for (k, v) in ivars {
                legacy_first.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    // A response in a callback whose position is unknown may precede
    // even the first declaration. Otherwise only its own and later
    // writes lose their replay: Rails may already have rendered.
    let mut halted = chained_filters.iter().any(|(f, _, _)| {
        matches!(f.kind, FilterKind::Before | FilterKind::Around)
            && applies(f)
            && (f.prepend || f.unread_options || matches!(f.kind, FilterKind::Around))
            && responds(f)
    });
    let mut blocked = crate::det::HashSet::default();
    let mut first: HashMap<Symbol, Ty> = HashMap::default();
    // `None` once a write the replay does not model has followed it.
    let mut replayed: HashMap<Symbol, Option<Ty>> = HashMap::default();
    for (i, (filter, _, _)) in chained_filters.iter().enumerate() {
        if !matches!(filter.kind, FilterKind::Before | FilterKind::Around)
            || !applies(filter)
        {
            continue;
        }
        halted |= responds(filter);
        let Some(fivars) = bindings.get(&filter.target) else {
            continue;
        };
        let placed = matches!(filter.kind, FilterKind::Before)
            && !filter.prepend
            && !filter.unread_options
            && !chained_filters[i + 1..]
                .iter()
                .any(|(f, _, _)| f.target == filter.target);
        let always = match bodies.get(&filter.target) {
            Some(body) if placed => ivars_always_assigned(body),
            _ => Vec::new(),
        };
        let guarded = filter.if_cond.is_some()
            || filter.unless_cond.is_some()
            || filter.if_cond_expr.is_some()
            || filter.unless_cond_expr.is_some()
            || filter.unread_guard;
        for (k, v) in fivars {
            if halted {
                blocked.insert(k.clone());
            }
            let modeled = always.contains(k) && !v.is_unknown() && !v.is_open();
            let join = |prev: &Ty| crate::analyze::body::join_ivar_slot(prev.clone(), v.clone());
            let next = match (modeled, guarded, replayed.get(k)) {
                (false, _, None) => None,
                (false, _, Some(_)) => Some(None),
                (true, false, _) => Some(Some(v.clone())),
                (true, true, Some(Some(prev))) => Some(Some(join(prev))),
                (true, true, Some(None)) => None,
                (true, true, None) => Some(Some(first.get(k).map_or_else(|| v.clone(), join))),
            };
            first.entry(k.clone()).or_insert_with(|| v.clone());
            if let Some(next) = next {
                replayed.insert(k.clone(), next);
            }
        }
    }
    let mut out: HashMap<Symbol, Ty> = first
        .into_iter()
        .map(|(k, ty)| match replayed.remove(&k) {
            Some(Some(replayed)) => (k, replayed),
            _ => (k, ty),
        })
        .collect();
    for k in blocked {
        if let Some(ty) = legacy_first.remove(&k) {
            out.insert(k, ty);
        }
    }
    out
}

/// Direct response calls only; no inference through callback helpers.
fn callback_may_respond(body: &Expr) -> bool {
    if let ExprNode::Send { recv, method, .. } = &*body.node
        && (recv.is_none() || recv.as_ref().is_some_and(|r| matches!(&*r.node, ExprNode::SelfRef)))
        && matches!(method.as_str(), "render" | "redirect_to" | "head")
    {
        return true;
    }
    let mut found = false;
    body.node.for_each_child(&mut |c| found |= callback_may_respond(c));
    found
}

/// The ivars `body` assigns as statements of its own (see
/// [`ivars_assigned_by_statement`]) before any statement that can leave
/// it early: a `return`, or a `next`/`break` outside a loop or block (a
/// block filter's body is itself a block). A write after such a
/// statement may never run.
fn ivars_always_assigned(body: &Expr) -> Vec<Symbol> {
    fn leaves_early(e: &Expr, in_loop: bool) -> bool {
        match &*e.node {
            ExprNode::Return { .. } => return true,
            ExprNode::Next { .. } | ExprNode::Break { .. } if !in_loop => return true,
            _ => {}
        }
        let in_loop =
            in_loop || matches!(&*e.node, ExprNode::While { .. } | ExprNode::Lambda { .. });
        let mut found = false;
        e.node
            .for_each_child(&mut |c| found = found || leaves_early(c, in_loop));
        found
    }
    let statements: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    let mut out = Vec::new();
    for stmt in statements {
        if leaves_early(stmt, false) {
            break;
        }
        out.extend(ivars_assigned_by_statement(stmt));
    }
    out
}

/// Build one controller's own segment of the resolved filter chain,
/// provenance-tagged (each entry carries the class or concern module
/// that declared it) and in Rails registration order: the class body is
/// walked top-to-bottom, so `before_action` lines land where written
/// and a concern's `included do` filters splice in at the `include`
/// site (Rails runs the block at include time). Concern includes close
/// transitively, dependencies first — ActiveSupport::Concern includes a
/// concern's own dependencies before running its `included` block —
/// and dedupe across the walk (Ruby `include` is idempotent). All
/// filter kinds are kept: the seeding paths read only Before/Around,
/// but the persisted `App::controller_resolutions` chain wants
/// After/Skip entries too.
///
/// Block-form filters (`before_action { @page = page }`) name no
/// method, so they survive ingest as `Unknown` body items (preserving
/// round-trip) rather than `Filter`s. Each is synthesized in place with
/// a sentinel target that can't collide with a real method (so it never
/// resolves a view) and carries the call itself in `Filter::block`, so
/// the trace can place and name it; the second return value carries its
/// harvested ivar bindings — the bodies were already typed by the Phase
/// 0 `Unknown`-item pass — for registration alongside real targets. A
/// block that assigns nothing still gets its chain entry: campfire's
/// `before_action do Current.request = request end` runs whether or not
/// it touches an ivar, and a trace that omits it is wrong. A block the
/// splice carried in from a concern is attributed to that concern
/// through `spliced_origin` (keyed by the same sentinel).
/// `only:`/`except:` on a block filter gate it like a named one.
fn build_sourced_filter_chain(
    controller: &Controller,
    spliced_origin: Option<&HashMap<Symbol, ClassId>>,
) -> (Vec<(Filter, ClassId)>, Vec<(Symbol, HashMap<Symbol, Ty>)>) {
    let own_id = controller.name.clone();
    let mut chain: Vec<(Filter, ClassId)> = Vec::new();
    let mut block_bindings: Vec<(Symbol, HashMap<Symbol, Ty>)> = Vec::new();

    let mut scope_consts = crate::ingest::controller::ScopeConsts::for_controller(controller);
    for (idx, item) in controller.body.iter().enumerate() {
        match item {
            ControllerBodyItem::Filter { filter, .. } => {
                let source = filter.from_concern.clone().unwrap_or_else(|| own_id.clone());
                chain.push((filter.clone(), source));
            }
            ControllerBodyItem::Unknown { expr, .. } => {
                crate::ingest::controller::record_expr_scope_const(expr, Some(&own_id), &mut scope_consts);
                let ExprNode::Send { recv: None, method, args: _, block, .. } = &*expr.node
                else {
                    continue;
                };
                match method.as_str() {
                    // `include` needs no arm: ingest's
                    // `splice_concerns_into_controllers` already copied the
                    // module's `included do` filters into this body, each
                    // tagged with `from_concern` for provenance. Splicing
                    // again here would double every concern filter.
                    "around_action" => {
                        let Some(block) = block else { continue };
                        // The attached block is a Lambda whose body is
                        // the filter code.
                        let body = match &*block.node {
                            ExprNode::Lambda { body, .. } => body,
                            _ => block,
                        };
                        let mut ivars: HashMap<Symbol, Ty> = HashMap::default();
                        extract_ivar_assignments(body, &mut ivars);
                        let target =
                            Symbol::from(format!("__{}_block_{idx}__", method.as_str()));
                        let (only, except) = block_filter_gates(expr);
                        let from_concern =
                            spliced_origin.and_then(|m| m.get(&target)).cloned();
                        let source = from_concern.clone().unwrap_or_else(|| own_id.clone());
                        chain.push((
                            Filter {
                                target_span: crate::span::Span::synthetic(),
                                kind: FilterKind::Around,
                                target: target.clone(),
                                from_concern,
                                only,
                                except,
                                only_style: crate::expr::ArrayStyle::default(),
                                except_style: crate::expr::ArrayStyle::default(),
                                if_cond: None,
                                unless_cond: None,
                                if_cond_expr: None,
                                unless_cond_expr: None,
                                unread_guard: false,
                                unread_options: false,
                                only_present: false,
                                block: Some(expr.clone()),
                                prepend: false,
                                forgery_strategy: None,
                            },
                            source,
                        ));
                        block_bindings.push((target, ivars));
                    }
                    // `before_action`/`after_action`/`prepend_before_action`
                    // whose target is a lambda/proc/block literal instead
                    // of a Symbol — the block-attached form handled above
                    // for `around_action`, or `before_action -> { … },
                    // only: […]`'s argument form, which has no attached
                    // block at all (`ingest::controller::
                    // lambda_filter_target` recognizes both surfaces so
                    // this arm and `report_unrecognized_controller_macros`
                    // / `build_filter_preamble` agree on what counts).
                    "before_action" | "after_action" | "prepend_before_action" => {
                        let Some(target_info) =
                            crate::ingest::controller::lambda_filter_target_with_consts(expr, Some(&own_id), &scope_consts)
                        else {
                            continue;
                        };
                        let kind = if method.as_str() == "after_action" {
                            FilterKind::After
                        } else {
                            FilterKind::Before
                        };
                        let mut ivars: HashMap<Symbol, Ty> = HashMap::default();
                        extract_ivar_assignments(&target_info.body, &mut ivars);
                        let target =
                            Symbol::from(format!("__{}_block_{idx}__", method.as_str()));
                        let from_concern =
                            spliced_origin.and_then(|m| m.get(&target)).cloned();
                        let source = from_concern.clone().unwrap_or_else(|| own_id.clone());
                        chain.push((
                            Filter {
                                target_span: crate::span::Span::synthetic(),
                                kind,
                                target: target.clone(),
                                from_concern,
                                only: target_info.only,
                                except: target_info.except,
                                only_style: crate::expr::ArrayStyle::default(),
                                except_style: crate::expr::ArrayStyle::default(),
                                if_cond: target_info.if_cond,
                                unless_cond: target_info.unless_cond,
                                if_cond_expr: target_info.if_cond_expr,
                                unless_cond_expr: target_info.unless_cond_expr,
                                unread_guard: target_info.unread_guard,
                                unread_options: target_info.unread_options,
                                only_present: target_info.only_present,
                                block: Some(expr.clone()),
                                prepend: target_info.prepend,
                                forgery_strategy: None,
                            },
                            source,
                        ));
                        block_bindings.push((target, ivars));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    (chain, block_bindings)
}

/// The body of a block-form model lifecycle hook — `after_save do … end`
/// or `after_create_commit -> { … }` — on the shape
/// `model_to_library::block_callback_shape` accepts and lowers to a method.
fn block_callback_body(expr: &Expr) -> Option<&Expr> {
    let shape = crate::lower::model_to_library::block_callback_shape(expr)?;
    match &*shape.callback.node {
        ExprNode::Lambda { body, .. } => Some(body),
        _ => None,
    }
}

/// `only:` / `except:` of a block-form filter call, from its keyword
/// hash: `before_action only: :show do … end`. Symbols or a symbol
/// array; anything else contributes nothing.
fn block_filter_gates(call: &Expr) -> (Vec<Symbol>, Vec<Symbol>) {
    let mut only = Vec::new();
    let mut except = Vec::new();
    let ExprNode::Send { args, .. } = &*call.node else { return (only, except) };
    let syms = |e: &Expr| -> Vec<Symbol> {
        let one = |e: &Expr| match &*e.node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.clone()),
            _ => None,
        };
        match &*e.node {
            ExprNode::Array { elements, .. } => elements.iter().filter_map(one).collect(),
            _ => one(e).into_iter().collect(),
        }
    };
    for a in args {
        let ExprNode::Hash { entries, .. } = &*a.node else { continue };
        for (k, v) in entries {
            let ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } } = &*k.node
            else {
                continue;
            };
            match key.as_str() {
                "only" => only = syms(v),
                "except" => except = syms(v),
                _ => {}
            }
        }
    }
    (only, except)
}

/// Join call-site observations into the parameter rows they name. A
/// row a site doesn't reach yet is seeded pending (`Var`) up to the
/// site's arity.
///
/// The size bound applies once to each row the fold touched, after
/// every observation is joined: `bound` doesn't distribute over the
/// join, so bounding after each pairwise join made a slot depend on
/// the order its call sites were visited in (#617).
/// What every vararg a `*rest` slot collects was observed as: the join
/// of the positions from the slot on, `Untyped` when any is unknown or
/// none was seen.
fn rest_element(observed: &[Ty]) -> Ty {
    let seen: Vec<&Ty> = observed.iter().filter(|t| !matches!(t, Ty::Var { .. })).collect();
    if seen.is_empty() || seen.iter().any(|t| matches!(t, Ty::Untyped)) {
        return Ty::Untyped;
    }
    seen.into_iter().cloned().reduce(unify_param_ty).unwrap_or(Ty::Untyped)
}

pub(crate) fn fold_param_observations(
    rows: &mut HashMap<ParamKey, Vec<Ty>>,
    observations: Vec<(ParamKey, Vec<Ty>)>,
) {
    let mut touched: BTreeSet<ParamKey> = BTreeSet::new();
    for (key, tys) in observations {
        join_param_observation(rows.entry(key.clone()).or_default(), tys);
        touched.insert(key);
    }
    for key in touched {
        if let Some(row) = rows.get_mut(&key) {
            bound_param_row(row);
        }
    }
}

impl Analyzer {
    /// Whether some call site may leave `key`'s slot `i` to its default.
    /// A call in a test counts by its method's name alone: the
    /// production rounds decide this before any test is typed, and a
    /// test receiver left untyped would otherwise hide the call.
    /// `keyword` names the slot when a call fills it by name: a test call
    /// leaves it out by not naming it, not by its positional count.
    fn defaulted(&self, key: &ParamKey, i: usize, keyword: Option<&Symbol>) -> bool {
        if self.test_call_arities.get(&key.1).is_some_and(|calls| calls.leave(i, keyword)) {
            return true;
        }
        let defaulted = self.defaulted_param_slots.lock().unwrap_or_else(|e| e.into_inner());
        defaulted.contains(&(key.clone(), i)) || defaulted.contains(&(key.clone(), usize::MAX))
    }

    fn apply_pinned_params(&mut self) {
        for (key, i) in &self.pinned_param_slots {
            // Not a slot no caller typed: `Var` there already reads as unknown, and `untyped` would change what the untyped fallback renders.
            if let Some(slot) = self.inferred_params.get_mut(key).and_then(|row| row.get_mut(*i)).filter(|t| !t.is_unknown()) {
                *slot = Ty::Untyped;
            }
        }
    }

    fn pin_open_params(&mut self) -> bool {
        let before = self.pinned_param_slots.len();
        self.pinned_param_slots.extend(self.open_param_slots.iter().cloned());
        if self.pinned_param_slots.len() == before {
            return false;
        }
        let rows = self.inferred_params.clone();
        self.apply_pinned_params();
        self.inferred_params != rows
    }
}

/// A pending observation that is no evidence the argument goes untyped; the join reads it as any other `Var`.
const NO_EVIDENCE: crate::ident::TyVar = crate::ident::TyVar(1);

/// The class a site whose receiver the analysis could not type is keyed to.
fn unknown_receiver() -> ClassId {
    ClassId(Symbol::from("?"))
}

/// A call on a receiver of unknown type, as a call of each app class
/// that defines an instance method of that name, when the app pins its
/// unresolved parameters (raabro's `Tree#subgather`, which fugit calls
/// with a Symbol on a tree the analysis does not type).
///
/// Each distinct call is expanded once. Untyped receivers are mostly
/// the same few calls (`x[k]`, `x.to_h`, a protobuf accessor) made
/// thousands of times, and a method named like that is defined by
/// thousands of classes, so expanding every site made a hundred
/// million sites a round on a large app. The observations they make
/// are joined, and a join is idempotent, so a repeat adds nothing; the
/// first of each is kept, in site order, so the rows come out in the
/// same order too.
struct GuessedSites<'a> {
    distinct: Vec<(Vec<&'a ClassId>, std::borrow::Cow<'a, SendSite>)>,
    /// Not an edge from each caller's parameter to each class's: calls handing on a parameter of their own differ in
    /// nothing else, and the two lists multiply. Both meet at a junction.
    forwards: Vec<((ParamKey, usize), (ParamKey, usize))>,
}

const JUNCTION: &str = "<call>";

fn is_junction(key: &ParamKey) -> bool {
    key.0.0.as_str() == JUNCTION
}

impl<'a> GuessedSites<'a> {
    fn of(unknown: &[&'a SendSite], app: &'a App) -> Self {
        let mut out = Self { distinct: Vec::new(), forwards: Vec::new() };
        if unknown.is_empty() || !app.pins_unresolved_params {
            return out;
        }
        let mut defining: HashMap<&Symbol, Vec<(&ClassId, &crate::dialect::MethodDef)>> = HashMap::default();
        for lc in &app.library_classes {
            // Not a private method: a call with a receiver never reaches one (MissionControl's private `offset(executions_or_jobs)` took the Integer of `executions_or_jobs.offset(offset_value)`).
            for m in lc.methods().filter(|m| m.receiver == MethodReceiver::Instance && m.visibility != crate::dialect::MethodVisibility::Private) {
                defining.entry(&m.name).or_default().push((&lc.name, m));
            }
        }
        let mut seen: HashMap<(&Symbol, SiteRecv, u64), Vec<usize>> = HashMap::default();
        let mut kept: Vec<(Vec<&ClassId>, Vec<&SendSite>)> = Vec::new();
        for &site in unknown {
            let Some(defs) = defining.get(&site.1) else { continue };
            let bucket = seen.entry((&site.1, site.4, site_shape_hash(site))).or_default();
            if let Some(&i) = bucket.iter().find(|&&i| kept[i].1[0].2 == site.2 && kept[i].1[0].3.passes_as(&site.3)) {
                if !site.3.forwarded.is_empty() {
                    kept[i].1.push(site);
                }
                continue;
            }
            bucket.push(kept.len());
            // Not a method the call would raise ArgumentError from: it is some other class's the call is made on.
            kept.push((defs.iter().filter(|(_, m)| takes_count(m, &site.3)).map(|(class, _)| *class).collect(), vec![site]));
        }
        let mut junctions = 0;
        for (classes, sites) in kept.into_iter().filter(|(classes, _)| !classes.is_empty()) {
            let mut site = std::borrow::Cow::Borrowed(sites[0]);
            if sites.iter().any(|s| s.3.forwarded != sites[0].3.forwarded) {
                let mut met: Vec<(usize, (ParamKey, usize))> = Vec::new();
                for (at, from) in sites.iter().flat_map(|s| &s.3.forwarded) {
                    let junction = match met.iter().find(|(i, _)| i == at) {
                        Some((_, junction)) => junction.clone(),
                        None => {
                            junctions += 1;
                            let key = (ClassId(Symbol::from(JUNCTION)), site.1.clone(), MethodReceiver::Instance);
                            met.push((*at, (key.clone(), junctions)));
                            (key, junctions)
                        }
                    };
                    out.forwards.push((from.clone(), junction));
                }
                site.to_mut().3.forwarded = met;
            }
            out.distinct.push((classes, site));
        }
        out
    }

    /// The site itself, read as a call of each class: a copy of its
    /// arguments per class was most of a round's time on a large app.
    fn calls(&self) -> Vec<(&ClassId, &SendSite)> {
        let mut calls = Vec::with_capacity(self.distinct.iter().map(|(classes, _)| classes.len()).sum());
        for (classes, site) in &self.distinct {
            calls.extend(classes.iter().map(|&class| (class, &**site)));
        }
        calls
    }
}

/// Could `method` be called with as many arguments as the site passes?
fn takes_count(method: &crate::dialect::MethodDef, site: &SiteKeywords) -> bool {
    use crate::ty::ParamKind;
    let Some(positional) = site.positional else { return true };
    // Not counted where a pass has made a keyword positional: the source's own list is gone.
    if method.params.iter().any(|p| p.from_keyword) {
        return true;
    }
    let count = |wanted: fn(&ParamKind) -> bool| method.params.iter().filter(|p| wanted(&p.ty_kind())).count();
    let required = count(|k| matches!(k, ParamKind::Required));
    let most = if count(|k| matches!(k, ParamKind::Rest)) > 0 { usize::MAX } else { required + count(|k| matches!(k, ParamKind::Optional)) };
    let keywords = count(|k| matches!(k, ParamKind::Keyword { .. } | ParamKind::KeywordRest)) > 0;
    let fits = |n: usize| (required..=most).contains(&n);
    // Keywords given to a method that takes none are one more Hash, or nothing where a `**` is empty.
    fits(positional) && (keywords || !site.group || site.keys.is_empty() || site.splat.is_some()) || !keywords && site.group && fits(positional + 1)
}

/// A hash of a site's argument and keyword types for bucketing repeats;
/// equal sites hash equal, and a bucket is still compared exactly.
fn site_shape_hash(site: &SendSite) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    for t in &site.2 {
        fixpoint_check::type_hash(t).hash(&mut h);
    }
    let kw = &site.3;
    (kw.group, kw.positional, kw.anonymous_forward).hash(&mut h);
    for (k, t) in &kw.keys {
        k.as_str().hash(&mut h);
        fixpoint_check::type_hash(t).hash(&mut h);
    }
    kw.splat.as_ref().map(fixpoint_check::type_hash).hash(&mut h);
    h.finish()
}

fn leaves_unknown(t: &Ty) -> bool {
    match t {
        Ty::Var { var } => *var != NO_EVIDENCE,
        Ty::Untyped => true,
        Ty::Union { variants } => variants.iter().any(leaves_unknown),
        _ => false,
    }
}

/// Join one call's argument types into a parameter row.
fn join_param_observation(entry: &mut Vec<Ty>, tys: Vec<Ty>) {
    if entry.len() < tys.len() {
        entry.resize(tys.len(), Ty::Var { var: crate::ident::TyVar(0) });
    }
    for (slot, observed) in entry.iter_mut().zip(tys) {
        *slot = unify_param_ty(std::mem::replace(slot, Ty::Bottom), observed);
    }
}

fn bound_param_row(row: &mut [Ty]) {
    for slot in row.iter_mut() {
        *slot = fixpoint_bound::bound(std::mem::replace(slot, Ty::Bottom));
    }
}

/// The row [`fold_param_observations`] gives one key with these
/// observations and no row before them.
fn fold_param_row(observations: &[Vec<Ty>]) -> Vec<Ty> {
    let mut row = Vec::new();
    for tys in observations {
        join_param_observation(&mut row, tys.clone());
    }
    bound_param_row(&mut row);
    row
}

/// Join a stored param type with a freshly observed argument type.
///
/// The slot is carried from one fixpoint round to the next and its
/// observations arrive in whatever order the call sites are visited,
/// so this is a lattice join: commutative, associative and idempotent,
/// with a pending `Var` as its identity (#617). It is defined on the
/// canonical arm set `union_of` builds (nested unions flattened, one
/// Hash and one Array spine, `Nil` kept as an arm, a pending `Var`
/// dropped beside any other arm, inside spines too), with each
/// top-level arm classified the same way whether it arrives bare or as
/// an arm of a union:
/// - pending (`Var`, no observation yet) is the identity. When only
///   `Var`s remain, the join keeps the one with the smallest id; that
///   is the slot seed `TyVar(0)`, so the seed stays the identity.
/// - `Untyped` (an argument nobody could type) is absorbed by a
///   non-nil concrete arm. It says nothing about the value, and letting
///   it into the union turns every concrete observation into `untyped`
///   downstream (gradual absorption at dispatch). campfire's
///   `start_new_session_for(user)` has three callers passing `User`
///   and one passing the result of a relation-delegated concern
///   finder the registry answers `untyped`; the parameter is a User.
/// - `Nil` alone does not absorb `Untyped`: `Nil | untyped` stays. A
///   nil observation beside an untyped one is no evidence that the
///   parameter is always nil, and collapsing it to `Nil` typed every
///   read of the parameter as a call on nil (the S2b Campfire case on
///   #617).
///
/// Forward note: once `Untyped` carries its provenance (pending,
/// unresolved, gradual; S2a on #617), only an unresolved `untyped` is
/// absorbed this way, and a gradual one stays an arm beside concrete
/// types. If arms with different provenance then share one `untyped`
/// arm, merging them must keep gradual (gradual wins), or the result
/// depends on the grouping again and the join stops being associative.
pub(crate) fn unify_param_ty(stored: Ty, observed: Ty) -> Ty {
    let joined = crate::analyze::body::drop_pending_arms(crate::analyze::body::union_of(stored, observed));
    let Ty::Union { variants } = joined else {
        return joined;
    };
    // `drop_pending_arms` leaves no `Var` in a union of two or more arms.
    if !variants.iter().any(|v| !v.is_unknown() && !matches!(v, Ty::Nil)) {
        return Ty::Union { variants };
    }
    if !variants.iter().any(|v| matches!(v, Ty::Untyped)) {
        return Ty::Union { variants };
    }
    let mut kept: Vec<Ty> = variants.into_iter().filter(|v| !matches!(v, Ty::Untyped)).collect();
    match kept.len() {
        1 => kept.pop().unwrap(),
        _ => Ty::Union { variants: kept.into() },
    }
}

/// Convert a controller class name into the view-path prefix.
/// `ArticlesController` → `articles`; namespaced controllers map each
/// module segment to a path segment (`Admin::UsersController` →
/// `admin/users`), matching Rails' template lookup. Strip the
/// `Controller` suffix, then snake_case per segment. Before the
/// per-segment split, `Admin::…` produced `admin::users` — no view is
/// ever named that, so namespaced controllers seeded nothing and every
/// ivar in their views went unresolved (131 Mastodon view files).
pub(crate) fn controller_view_prefix(class_id: &ClassId) -> String {
    let name = class_id.0.as_str();
    let stripped = name.strip_suffix("Controller").unwrap_or(name);
    stripped
        .split("::")
        .map(crate::naming::snake_case)
        .collect::<Vec<_>>()
        .join("/")
}

/// Determine which view path an action's RenderTarget names — `None` if
/// the action doesn't render a template (redirect, JSON, head).
pub(crate) fn view_name_for_action(controller: &ClassId, action: &Action) -> Option<Symbol> {
    let prefix = controller_view_prefix(controller);
    match &action.renders {
        RenderTarget::Inferred => {
            Some(Symbol::from(format!("{}/{}", prefix, action.name.as_str())))
        }
        RenderTarget::Template { name, .. } => {
            let n = name.as_str();
            if n.contains('/') {
                Some(Symbol::from(n))
            } else {
                Some(Symbol::from(format!("{}/{}", prefix, n)))
            }
        }
        RenderTarget::Redirect { .. }
        | RenderTarget::Json { .. }
        | RenderTarget::Head { .. } => None,
    }
}

/// Walk an action body collecting every `@ivar = expr` assignment into
/// `out`, keyed by ivar name → expression type. Used to seed the view's
/// Ctx so that `@post.title` in the template resolves against the action
/// that renders it.
///
/// Walks through branching constructs (If, RescueModifier) so ivars set
/// conditionally still show up. Deliberately does NOT walk into blocks
/// (Lambda bodies): ivars assigned inside iteration are run-time per-element
/// state, not the "data the controller passes to the view."
/// Walk a model's `Vec<ModelBodyItem>` collecting every in-class
/// constant assignment (`FLAGGABLE_DAYS = 7`, `COMMENT_REASONS =
/// {...}`, etc.) into a name→type table the body-typer's
/// `Ctx::constants` map consumes. Returns only those constants whose
/// RHS has been typed (Pass 0 in the model loop populates
/// `value.ty` by running the body-typer over each `Unknown` item
/// before this extraction runs).
///
/// Constants land in `ModelBodyItem::Unknown` because the model-body
/// classifier doesn't have a `Constant` variant — they're just bare
/// `Assign { LValue::Const, value }` expressions sitting at class
/// scope. The name comes from the LValue's path (last segment for
/// the common single-name case; qualified writes `Foo::BAR = 1` use
/// the joined path as their key, matching how the body-typer's
/// Const-read arm looks up `path.last()`).
/// Register a hardcoded stdlib/library class into the dispatch registry
/// with the given class (singleton) and instance method return types.
/// Never clobbers an app-defined method or class of the same name —
/// `.or_insert` means a real `def` always wins, so this only fills gaps
/// the app didn't define. Used for the Ruby stdlib catalog (SecureRandom,
/// File, Dir, Math, CGI, ERB::Util, Digest::*, URI, Set) in `Analyzer::new`.
pub(crate) fn extract_const_assignments(body: &[ModelBodyItem]) -> HashMap<Symbol, Ty> {
    let mut out: HashMap<Symbol, Ty> = HashMap::default();
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        record_const(expr, &mut out);
    }
    out
}

/// Controller analog of [`extract_const_assignments`] — same shape,
/// different body-item enum. Controllers like `comments_controller.rb`
/// declare in-class constants (`COMMENTS_PER_PAGE = 20`,
/// `TOTP_SESSION_TIMEOUT = (60 * 15)`) the same way models do; the
/// body-typer needs the resulting name→type table to avoid the
/// `Ty::Class { id: ConstName }` fallback when method bodies
/// reference these constants.
pub(crate) fn extract_controller_const_assignments(
    body: &[ControllerBodyItem],
) -> HashMap<Symbol, Ty> {
    let mut out: HashMap<Symbol, Ty> = HashMap::default();
    for item in body {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        record_const(expr, &mut out);
    }
    out
}

/// Collect the modules a controller mixes in via top-level
/// `include X` / `include X, Y` calls (round-tripped as `Unknown`
/// body items). Each becomes a `ClassId` whose registered instance
/// methods dispatch will consult for the controller. `include` with a
/// non-constant argument (rare metaprogramming) is skipped.
/// Reader type for an association, derived from cardinality:
/// `belongs_to`/`has_one` → `Target?` (nil before assignment / on a
/// missing optional), `has_many`/HABTM → `Array[Target]` (the
/// chainable relation stand-in). The writer twin (`name=`) accepts the
/// same shape. Shared by the model's own declarations and by
/// concern-`included do` declarations so both register identically.
fn association_member_ty(assoc: &crate::dialect::Association) -> (Symbol, Ty) {
    use crate::dialect::Association;
    match assoc {
        // Polymorphic belongs_to with a resolved implementor set —
        // the reader yields any implementor (or nil); dispatch on the
        // union resolves member-wise. Unresolved (a framework record
        // ingest synthesizes after resolving the sets, see
        // `resolve_polymorphic_targets`) falls through to the
        // phantom-target arm below.
        Association::BelongsTo { name, polymorphic: true, polymorphic_targets, .. }
            if !polymorphic_targets.is_empty() =>
        {
            let mut variants: Vec<Ty> = polymorphic_targets
                .iter()
                .map(|t| Ty::Class { id: t.clone(), args: vec![].into() })
                .collect();
            variants.push(Ty::Nil);
            (name.clone(), Ty::Union { variants: variants.into() })
        }
        Association::BelongsTo { name, target, .. }
        | Association::HasOne { name, target, .. } => (
            name.clone(),
            Ty::Union {
                variants: vec![Ty::Class { id: target.clone(), args: vec![].into() }, Ty::Nil].into(),
            },
        ),
        Association::HasMany { name, target, .. }
        | Association::HasAndBelongsToMany { name, target, .. } => (
            name.clone(),
            Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: target.clone(), args: vec![].into() }) },
        ),
    }
}

/// Each association whose class the registry doesn't hold: no app model
/// or class, framework class or modeled gem defines it. Rails finds it at
/// the first read (a gem's model, in a real app); the emitted tree has no
/// such class, and the query built on it raises where it runs. Refused at
/// the declaration as naming the constant is (`constant not supported`).
/// A polymorphic `belongs_to` names no class.
fn unknown_association_targets(app: &App, classes: &HashMap<ClassId, ClassInfo>) -> Vec<crate::diagnostic::Diagnostic> {
    use crate::dialect::Association;
    let mut out = Vec::new();
    for model in &app.models {
        for (span, assoc) in model.spanned_associations() {
            let target = match assoc {
                Association::BelongsTo { polymorphic: true, .. } => continue,
                Association::BelongsTo { target, .. }
                | Association::HasOne { target, .. }
                | Association::HasMany { target, .. }
                | Association::HasAndBelongsToMany { target, .. } => target,
            };
            if target.0.as_str().is_empty() || classes.contains_key(target) {
                continue;
            }
            out.push(crate::diagnostic::Diagnostic::unsupported(span, None, "constant", target.0.as_str().to_string()));
        }
    }
    out
}

/// The singular-association BUILDERS Rails generates beside the reader:
/// `build_<name>` / `create_<name>` / `create_<name>!` answer the new
/// target record (never nil — `create_` returns the unsaved record on
/// failure, `create_!` raises), and `reload_<name>` re-reads the
/// association, nil when there is none. campfire's `User::Bot` does
/// `user.create_webhook!(url:)` on a `has_one :webhook`. Collections
/// build through their proxy (`user.posts.build`), which the Array
/// representation already answers, so `has_many` contributes only
/// `<singular>_ids` (`synth_has_many_id_reader`).
fn association_builder_members(
    assoc: &crate::dialect::Association,
    models: &[crate::dialect::Model],
    module_ids_readers: &HashSet<Symbol>,
) -> Vec<(Symbol, Ty)> {
    use crate::dialect::Association;
    let (name, target) = match assoc {
        Association::BelongsTo { name, target, polymorphic: false, .. }
        | Association::HasOne { name, target, .. } => (name, target),
        Association::HasMany { name, target, .. } => {
            let ids = Symbol::from(format!("{}_ids", crate::naming::singularize(name.as_str())));
            // One a module writes is called instead where the model includes it, and answers what it likes.
            if module_ids_readers.contains(&ids) {
                return vec![(ids, Ty::Untyped)];
            }
            let id = crate::lower::model_to_library::associations::record_id_ty(models, target);
            return vec![(ids, Ty::Array { elem: id.into() })];
        }
        _ => return Vec::new(),
    };
    let record = Ty::Class { id: target.clone(), args: vec![].into() };
    let n = name.as_str();
    vec![
        // What `super` in the model's own reader calls (`column_accessors::rewrite_super`).
        (Symbol::from(format!("_read_{n}_raw")), Ty::Union { variants: vec![record.clone(), Ty::Nil].into() }),
        (Symbol::from(format!("build_{n}")), record.clone()),
        (Symbol::from(format!("create_{n}")), record.clone()),
        (Symbol::from(format!("create_{n}!")), record.clone()),
        (
            Symbol::from(format!("reload_{n}")),
            Ty::Union { variants: vec![record, Ty::Nil].into() },
        ),
        (Symbol::from(format!("reset_{n}")), if matches!(assoc, Association::BelongsTo { .. }) { Ty::Bool } else { Ty::Nil }),
    ]
}

pub(crate) fn singleton_of(ty: Option<&Ty>) -> Option<&Ty> {
    match ty {
        Some(Ty::Class { id, args }) if id.0.as_str() == "Class" && args.len() == 1 => Some(&args[0]),
        _ => None,
    }
}

/// The union of answers that are each a class object (`Class[C]` or a
/// union of them), or None when any answer is missing or not one.
fn class_object_union(answers: &[Option<&Ty>]) -> Option<Ty> {
    let mut classes: Vec<Ty> = Vec::new();
    for answer in answers {
        let variants = match (*answer)? {
            Ty::Union { variants } => variants.iter().cloned().collect(),
            ty => vec![ty.clone()],
        };
        for ty in variants {
            singleton_of(Some(&ty))?;
            if !classes.contains(&ty) {
                classes.push(ty);
            }
        }
    }
    Ty::canonicalize_variants(&mut classes);
    Some(match classes.len() {
        1 => classes.pop().unwrap(),
        _ => Ty::Union { variants: classes.into() },
    })
}

/// Generic library classes keep instance slots separate from singleton
/// storage. A caller may read a class ivar before any writer has run.
pub(crate) fn library_ivars<'a>(
    methods: impl Iterator<Item = &'a crate::dialect::MethodDef>,
    separate_class: bool,
) -> (HashMap<Symbol, Ty>, HashMap<Symbol, Ty>) {
    let (mut instance, mut class) = (HashMap::default(), HashMap::default());
    for m in methods {
        let bindings = if separate_class && m.receiver == crate::dialect::MethodReceiver::Class {
            &mut class
        } else {
            &mut instance
        };
        extract_ivar_assignments(&m.body, bindings);
    }
    for ty in class.values_mut() {
        *ty = union_of(ty.clone(), Ty::Nil);
    }
    (instance, class)
}

// Recorded flat, a class object argument would type its parameter as an instance of that class.
pub(crate) fn class_object_arg_ty(arg: &Expr, ty: Ty) -> Ty {
    // `x.class` is typed as x's own class (so `self.class.find` dispatches), which as a parameter declared an instance.
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*arg.node
        && method.as_str() == "class"
        && args.is_empty()
        // An overridden `class` returns the declared value, which can be an instance.
        && r.decisions & (crate::expr::CLASS_OBJECT_VALUE | crate::expr::RESOLVED_OPERATOR_RECEIVER) == 0
        && matches!(&ty, Ty::Class { id, .. } if !matches!(id.0.as_str(), "Class" | "Module"))
    {
        return Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![ty].into() };
    }
    match ty {
        Ty::Class { ref args, .. }
            if arg.decisions & crate::expr::CLASS_OBJECT_VALUE != 0 && args.is_empty() =>
        {
            Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![ty.clone()].into() }
        }
        ty => ty,
    }
}

// In an eval block self is the receiver itself, including a reopened
// core class. An Array contributes Array here, never its element type.
fn eval_block_owners(ty: &Ty) -> Vec<ClassId> {
    match ty {
        Ty::Union { variants } => variants.iter().flat_map(eval_block_owners).collect(),
        Ty::Bool => vec![ClassId("TrueClass".into()), ClassId("FalseClass".into())],
        _ => match crate::lower::send_dispatch::builtin_class(ty) {
            Some(name) => vec![ClassId(name.into())],
            None => direct_class_ids(ty),
        },
    }
}

/// Class ids a typed call receiver contributes to param unify and the
/// reverse call graph. Mirrors the receivers dispatch actually chases:
/// bare Class, Relation→model, Array elem, and Class arms of a Union.
fn direct_class_ids(ty: &Ty) -> Vec<ClassId> {
    match ty {
        _ if let Some(of) = singleton_of(Some(ty)) => direct_class_ids(of),
        Ty::Class { id, .. } => vec![id.clone()],
        Ty::Union { variants } => variants.iter().flat_map(direct_class_ids).collect(),
        _ => Vec::new(),
    }
}

fn class_ids_for_call_receiver(ty: &Ty) -> Vec<ClassId> {
    match ty {
        _ if let Some(of) = singleton_of(Some(ty)) => class_ids_for_call_receiver(of),
        Ty::Class { id, .. } => vec![id.clone()],
        Ty::Relation { of } => vec![of.clone()],
        Ty::Array { elem } => class_ids_for_call_receiver(elem),
        Ty::Union { variants } => {
            let mut out = Vec::new();
            for v in variants {
                for id in class_ids_for_call_receiver(v) {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// The module a mixin's constant path names. Ingest keeps `::A::B`'s
/// root as an empty first segment (`["", "A", "B"]`); a mixin resolves
/// it from the top level, so it is `A::B`. Joined whole it read as
/// `::A::B`, which no registry entry carries: `include ::A::B` was
/// refused as unresolved and its `ClassMethods` never reached the
/// class side.
pub(crate) fn mixin_path_id(path: &[Symbol]) -> ClassId {
    let path = match path.split_first() {
        Some((head, rest)) if head.as_str().is_empty() => rest,
        _ => path,
    };
    ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")))
}

/// The model-side twin of [`controller_includes`]: modules a model mixes
/// in via top-level `include X` calls (round-tripped as `Unknown` body
/// items).
/// Names a class body (a model's, or a concern's `included do`) redefines as
/// instance methods: `def x`, `alias_method :x, ...`, `define_method :x`,
/// `attr_reader/attr_accessor :x`. (`alias x y` is already a `Method` item.)
fn redefined_reader_names(items: &[ModelBodyItem], out: &mut BTreeSet<Symbol>) {
    for item in items {
        match item {
            ModelBodyItem::Method { method, .. }
                if method.receiver == crate::dialect::MethodReceiver::Instance =>
            {
                out.insert(method.name.clone());
            }
            ModelBodyItem::Unknown { expr, .. } => {
                let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
                if matches!(
                    method.as_str(),
                    "alias_method" | "define_method" | "attr_reader" | "attr_accessor"
                ) {
                    // `alias_method :new, :old` and `define_method :name`
                    // redefine their first argument; `attr_*` every one.
                    let take = if method.as_str().starts_with("attr_") { args.len() } else { 1 };
                    for arg in args.iter().take(take) {
                        if let ExprNode::Lit { value: crate::expr::Literal::Sym { value } } = &*arg.node {
                            out.insert(value.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// The source ownership facts shared by class and association finder lowering.
pub(crate) fn source_finder_classes(app: &App, resolver: &ConstResolver) -> HashMap<ClassId, ClassInfo> {
    let mut declarations: HashMap<ClassId, Vec<ClassInfo>> = HashMap::default();
    for model in &app.models {
        let mut info = crate::analyze::ClassInfo::default();
        info.parent = model.parent.clone();
        info.attributes = model.attributes.clone();
        // A prepended module's methods answer on the model too, ahead of
        // its own; a callback it registers names them.
        info.includes = model_mixins(model);
        info.source_instance_methods = model.methods().filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.clone()).collect();
        info.unresolved_include = model.body.iter().any(|item| matches!(item,
            ModelBodyItem::Unknown { expr, .. } if matches!(expr.diagnostic(),
                Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "include")));
        info.source_class_methods = model.methods()
            .filter(|m| m.receiver == MethodReceiver::Class)
            .map(|m| m.name.clone()).collect();
        info.source_class_methods.extend(model.scopes().map(|s| s.name.clone()));
        declarations.entry(model.name.clone()).or_default().push(info);
    }
    for class in &app.library_classes {
        let mut info = crate::analyze::ClassInfo::default();
        info.parent = class.parent.clone();
        info.source_class_methods = class.methods()
            .filter(|m| m.receiver == MethodReceiver::Class)
            .map(|m| m.name.clone()).collect();
        info.source_instance_methods = class.methods()
            .filter(|m| m.receiver == MethodReceiver::Instance)
            .map(|m| m.name.clone()).collect();
        info.includes = class.cloned_includes();
        info.unresolved_include = class.calls().any(|expr| matches!(expr.diagnostic(),
            Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "include"));
        declarations.entry(class.name.clone()).or_default().push(info);
    }
    // Ingest retains each model declaration separately. Without a whole-class
    // merge contract, no declaration can stand in for the others' dispatch.
    let mut classes = declarations.into_iter().map(|(id, mut parts)| {
        let info = if parts.len() == 1 { parts.pop().unwrap() } else {
            ClassInfo { finder_ownership_ambiguous: true, ..Default::default() }
        };
        (id, info)
    }).collect();
    record_class_side_ownership(&mut classes, app, resolver);
    classes
}

/// [`source_finder_classes`] with a class written in several places read as one class: what it defines somewhere, for a
/// caller that does not ask which definition runs.
pub(crate) fn merged_source_classes(app: &App) -> HashMap<ClassId, ClassInfo> {
    let mut classes = source_finder_classes(app, &app.const_resolver.for_sources(&app.sources));
    let models = app.models.iter().map(|m| (&m.name, &m.parent, model_mixins(m), m.methods().collect::<Vec<_>>()));
    let library = app.library_classes.iter().map(|c| (&c.name, &c.parent, c.cloned_includes(), c.methods().collect()));
    for (id, parent, includes, methods) in models.chain(library) {
        let Some(info) = classes.get_mut(id).filter(|info| info.finder_ownership_ambiguous) else { continue };
        info.parent = info.parent.take().or_else(|| parent.clone());
        info.includes.extend(includes);
        for method in methods {
            let side = match method.receiver {
                MethodReceiver::Class => &mut info.source_class_methods,
                MethodReceiver::Instance => &mut info.source_instance_methods,
            };
            side.insert(method.name.clone());
        }
    }
    classes.values_mut().for_each(|info| info.finder_ownership_ambiguous = false);
    classes
}

/// `def each(&block) = <collection>.each(&block)`, the block handed on untouched.
fn forwards_block_to_each(method: &crate::dialect::MethodDef) -> bool {
    let Some(block) = method.block_param.as_ref() else { return false };
    let mut tail = &method.body;
    while let ExprNode::Seq { exprs } = &*tail.node {
        let [only] = exprs.as_slice() else { return false };
        tail = only;
    }
    matches!(&*tail.node, ExprNode::Send { recv: Some(_), method, args, block: Some(passed), .. }
        if method.as_str() == "each" && args.is_empty()
            && matches!(&*passed.node, ExprNode::Var { name, .. } if *name == block.name))
}

/// Shared by ingest qualification and the typed finder registry. Retained
/// hooks are effects, whereas expanded carriers already have concrete defs.
pub(crate) fn record_class_side_ownership(classes: &mut HashMap<ClassId, ClassInfo>, app: &App, resolver: &ConstResolver) {
    // The inference registry must refuse the same ownership proof as lowering.
    let mut declared = crate::det::HashSet::default();
    for id in app.models.iter().map(|model| &model.name)
        .chain(app.library_classes.iter().map(|class| &class.name))
    {
        if !declared.insert(id) {
            classes.entry(id.clone()).or_default().finder_ownership_ambiguous = true;
        }
    }
    // Explicit SDK surfaces that cannot own framework finders: Forwardable
    // defines instance delegates; T::Sig contributes only the consumed `sig`
    // annotation DSL. Source reopenings and existing declaration tables win.
    // Other missing extensions remain unknown, including configurable gems.
    for name in ["Forwardable", "T::Sig"] {
        if !resolver.has_source_namespace(name) {
            classes.entry(ClassId(Symbol::from(name))).or_insert_with(|| ClassInfo {
                is_module: true, ..Default::default()
            });
        }
    }
    enum MixinEvent {
        Include(crate::span::Span, Vec<ClassId>),
        Extend(crate::span::Span, Vec<ClassId>),
    }
    impl MixinEvent {
        fn span(&self) -> crate::span::Span {
            match self {
                MixinEvent::Include(span, _) | MixinEvent::Extend(span, _) => *span,
            }
        }
    }
    fn extend_events<'a>(exprs: impl Iterator<Item = &'a Expr>, resolver: &ConstResolver) -> Vec<MixinEvent> {
        let mut out = Vec::new();
        for expr in exprs {
            let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
            if method.as_str() != "extend" { continue; }
            let mut mods = Vec::new();
            for arg in args {
                let ExprNode::Const { path } = &*arg.node else { continue };
                mods.push(resolver.namespace(arg.span, path).cloned().unwrap_or_else(|| mixin_path_id(path)));
            }
            if !mods.is_empty() {
                out.push(MixinEvent::Extend(expr.span, mods));
            }
        }
        out
    }
    fn is_pure_guard_expr(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Lit { .. }
            | ExprNode::Var { .. }
            | ExprNode::Ivar { .. }
            | ExprNode::Const { .. }
            | ExprNode::SelfRef => true,
            ExprNode::BoolOp { left, right, .. } => is_pure_guard_expr(left) && is_pure_guard_expr(right),
            ExprNode::Defined { operand } => match &*operand.node {
                ExprNode::Const { .. }
                | ExprNode::Var { .. }
                | ExprNode::Ivar { .. }
                | ExprNode::SelfRef => true,
                // `defined?(base::VERSION)` ingests as `Defined { operand: Send { recv: Some(base), method: "const_get", args: [Lit(Sym)] } }`.
                // Ruby evaluates `recv` without calling the outer method; require pure `recv` and `args`.
                ExprNode::Send { recv, args, block: None, .. } => {
                    recv.as_ref().is_none_or(is_pure_guard_expr) && args.iter().all(is_pure_guard_expr)
                }
                _ => false,
            },
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                if matches!(
                    method.as_str(),
                    "!" | "==" | "!=" | "===" | "<" | "<=" | ">" | ">="
                        | "nil?" | "is_a?" | "kind_of?" | "instance_of?"
                        | "const_defined?" | "respond_to?" | "method_defined?"
                        | "include?" | "ancestors" | "class" | "name"
                ) =>
            {
                is_pure_guard_expr(recv) && args.iter().all(is_pure_guard_expr)
            }
            _ => false,
        }
    }
    // `extended` gathers the modules a hook `extend`s its argument with (version_gem's `base.extend(Api)`).
    // `resolved` records hook methods whose entire effect is captured by static `extend`/`include`
    // delegation (no `define_singleton_method`, no unmodeled statements), so ownership can look
    // through `hook_extensions` instead of flagging them as an unknown class-side hook.
    #[allow(clippy::too_many_arguments)]
    fn hook_methods(
        includes: &[ClassId],
        hook: &str,
        app: &App,
        by_name: &crate::ingest::LibraryClassesByName,
        resolver: &ConstResolver,
        seen: &mut HashMap<(ClassId, String), Option<bool>>,
        extended: &mut Vec<ClassId>,
        hook_includes: &mut Vec<ClassId>,
        resolved: &mut crate::det::HashSet<(ClassId, crate::span::Span)>,
    ) -> (crate::det::HashSet<Symbol>, bool) {
        #[allow(clippy::too_many_arguments)]
        fn body(
            expr: &Expr,
            target: &Symbol,
            app: &App,
            by_name: &crate::ingest::LibraryClassesByName,
            resolver: &ConstResolver,
            seen: &mut HashMap<(ClassId, String), Option<bool>>,
            extended: &mut Vec<ClassId>,
            hook_includes: &mut Vec<ClassId>,
            resolved: &mut crate::det::HashSet<(ClassId, crate::span::Span)>,
        ) -> Option<(crate::det::HashSet<Symbol>, bool)> {
            fn raises_or_nothing(e: &Expr) -> bool {
                match &*e.node {
                    ExprNode::Raise { .. } | ExprNode::Lit { value: crate::expr::Literal::Nil } => true,
                    ExprNode::Send { recv: None, method, .. } => method.as_str() == "raise",
                    ExprNode::Seq { exprs } => exprs.iter().all(raises_or_nothing),
                    _ => false,
                }
            }
            let mut methods = crate::det::HashSet::default();
            let mut pure_mixin = true;
            match &*expr.node {
                ExprNode::Seq { exprs } => for expr in exprs {
                    let (m, p) = body(expr, target, app, by_name, resolver, seen, extended, hook_includes, resolved)?;
                    methods.extend(m);
                    pure_mixin &= p;
                    if matches!(&*expr.node, ExprNode::Return { .. }) { break; }
                },
                ExprNode::Return { value } => return body(value, target, app, by_name, resolver, seen, extended, hook_includes, resolved),
                ExprNode::Lit { .. } => {},
                // `raise Error, "…" unless defined?(base::VERSION)`: a guard installs nothing on the paths that go on,
                // provided the predicate itself is side-effect-free.
                ExprNode::If { cond, then_branch, else_branch }
                    if raises_or_nothing(then_branch) && raises_or_nothing(else_branch) =>
                {
                    if !is_pure_guard_expr(cond) {
                        return None;
                    }
                },
                ExprNode::Send { recv: Some(recv), method, args, block, .. }
                    if matches!(&*recv.node, ExprNode::Var { name, .. } if name == target) => {
                    if method.as_str() == "define_singleton_method" && block.is_some() && args.len() == 1 {
                        let ExprNode::Lit { value: crate::expr::Literal::Sym { value } } = &*args[0].node else { return None };
                        methods.insert(value.clone());
                        pure_mixin = false;
                    } else if matches!(method.as_str(), "include" | "extend") && block.is_none() {
                        let mut modules = Vec::new();
                        for arg in args {
                            let ExprNode::Const { path } = &*arg.node else { return None };
                            modules.push(resolver.namespace(arg.span, path).cloned().unwrap_or_else(|| mixin_path_id(path)));
                        }
                        // Ruby runs `extend A, B` and `include A, B` right-to-left (`B` first, then `A`),
                        // so `A` ends up ahead of `B` in the singleton ancestor chain (last pushed wins LIFO).
                        let sub_hook = if method.as_str() == "include" { "included" } else { "extended" };
                        for module in modules.iter().rev() {
                            if method.as_str() == "extend" {
                                extended.push(module.clone());
                            } else {
                                hook_includes.push(module.clone());
                            }
                            let (m, p) = hook_methods(
                                std::slice::from_ref(module),
                                sub_hook,
                                app,
                                by_name,
                                resolver,
                                seen,
                                extended,
                                hook_includes,
                                resolved,
                            );
                            methods.extend(m);
                            pure_mixin &= p;
                        }
                    } else { return None; }
                },
                _ => return None,
            }
            Some((methods, pure_mixin))
        }
        let mut methods = crate::det::HashSet::default();
        let mut all_pure = true;
        for id in includes {
            let key = (id.clone(), hook.to_owned());
            if let Some(prev) = seen.get(&key) {
                if *prev != Some(true) {
                    all_pure = false;
                }
                continue;
            }
            seen.insert(key.clone(), None);
            // A plain inclusion does not copy another module's singleton
            // hook. Follow only explicit registration on the hook target.
            let Some(defs) = by_name.get(id) else {
                // An unavailable module (e.g. `base.include External`) may define
                // an `included`/`extended` hook installing class methods. Keep the
                // enclosing hook unresolved unless it is an explicit inert SDK module.
                let known_inert = matches!(id.0.as_str(), "Forwardable" | "T::Sig")
                    && !resolver.has_source_namespace(id.0.as_str());
                seen.insert(key, Some(known_inert));
                if !known_inert {
                    all_pure = false;
                }
                continue;
            };
            let matching: Vec<_> = defs.iter().rev()
                .flat_map(|class| class.methods().rev())
                .filter(|method| method.receiver == MethodReceiver::Class && method.name.as_str() == hook)
                .collect();
            let Some(&method) = matching.first() else {
                seen.insert(key, Some(true));
                continue;
            };
            // Require a single positional, non-rest, non-keyword, non-forwarding target parameter:
            // `def self.included(*base)` binds an Array, not the including class.
            let positional_target = method.params.len() == 1
                && !method.params[0].rest
                && !method.params[0].keyword
                && !method.params[0].forwarding
                && !method.params[0].name.as_str().is_empty();
            if positional_target {
                let mut found = Vec::new();
                let mut found_inc = Vec::new();
                let mut sub_resolved = crate::det::HashSet::default();
                if let Some((installed, body_pure)) = body(
                    &method.body,
                    &method.params[0].name,
                    app,
                    by_name,
                    resolver,
                    seen,
                    &mut found,
                    &mut found_inc,
                    &mut sub_resolved,
                ) {
                    methods.extend(installed.iter().cloned());
                    extended.extend(found);
                    hook_includes.extend(found_inc);
                    resolved.extend(sub_resolved);
                    let simple_sig = matching.len() == 1
                        && method.params[0].default.is_none()
                        && method.block_param.is_none();
                    let this_pure = body_pure && installed.is_empty() && simple_sig;
                    seen.insert(key, Some(this_pure));
                    if this_pure {
                        resolved.insert((id.clone(), method.name_span));
                    } else {
                        all_pure = false;
                    }
                } else {
                    seen.insert(key, Some(false));
                    all_pure = false;
                }
            } else {
                seen.insert(key, Some(false));
                all_pure = false;
            }
        }
        (methods, all_pure)
    }
    // `Pinned::Version.extend(Pinned::Basic)` as a gem file loads (version_gem's pinning, its `class_eval` block
    // as calls): the receiver's own extension, as the statement in its body would be.
    let mut loaded: HashMap<ClassId, Vec<MixinEvent>> = HashMap::default();
    for program in &app.file_programs {
        for item in &program.items {
            let crate::app::ProgramItem::Statement(e) = item else { continue };
            let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else { continue };
            let ExprNode::Const { path } = &*recv.node else { continue };
            if method.as_str() != "extend" { continue; }
            let Some(owner) = resolver.namespace(recv.span, path).cloned() else { continue };
            let mut mods = Vec::new();
            for arg in args {
                let ExprNode::Const { path } = &*arg.node else { continue };
                mods.push(resolver.namespace(arg.span, path).cloned().unwrap_or_else(|| mixin_path_id(path)));
            }
            if !mods.is_empty() {
                loaded.entry(owner).or_default().push(MixinEvent::Extend(e.span, mods));
            }
        }
    }
    let by_name = crate::ingest::library_classes_by_name(app);
    let push_unique = |list: &mut Vec<ClassId>, module: ClassId| {
        if !list.contains(&module) {
            list.push(module);
        }
    };
    let replay_events = |events: &[MixinEvent],
                         explicit: &mut Vec<ClassId>,
                         hooked: &mut Vec<ClassId>,
                         ordered: &mut Vec<ClassId>,
                         hook_inc: &mut Vec<ClassId>,
                         installed: &mut crate::det::HashSet<Symbol>,
                         resolved: &mut crate::det::HashSet<(ClassId, crate::span::Span)>| {
        let mut seen: HashMap<(ClassId, String), Option<bool>> = HashMap::default();
        for event in events {
            match event {
                MixinEvent::Include(_, mods) => {
                    for module in mods.iter().rev() {
                        let mut step_hooked = Vec::new();
                        let (m, _) = hook_methods(
                            std::slice::from_ref(module),
                            "included",
                            app,
                            &by_name,
                            resolver,
                            &mut seen,
                            &mut step_hooked,
                            hook_inc,
                            resolved,
                        );
                        installed.extend(m);
                        for ext in step_hooked {
                            push_unique(hooked, ext.clone());
                            push_unique(ordered, ext);
                        }
                    }
                }
                MixinEvent::Extend(_, mods) => {
                    for module in mods.iter().rev() {
                        explicit.push(module.clone());
                        push_unique(ordered, module.clone());
                        let mut step_hooked = Vec::new();
                        let (m, _) = hook_methods(
                            std::slice::from_ref(module),
                            "extended",
                            app,
                            &by_name,
                            resolver,
                            &mut seen,
                            &mut step_hooked,
                            hook_inc,
                            resolved,
                        );
                        installed.extend(m);
                        for ext in step_hooked {
                            push_unique(hooked, ext.clone());
                            push_unique(ordered, ext);
                        }
                    }
                }
            }
        }
    };

    // Models: `model.body` carries `include` and `extend` statements in exact source execution order.
    for model in &app.models {
        let mut body_events = Vec::new();
        let mut includes = Vec::new();
        for item in &model.body {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
            if method.as_str() == "include" {
                let mut mods = Vec::new();
                for arg in args {
                    let ExprNode::Const { path } = &*arg.node else { continue };
                    let id = mixin_path_id(path);
                    let segs: Vec<&str> = id.0.as_str().split("::").collect();
                    if crate::ingest::util::is_active_model_marker_include(&segs)
                        || crate::ingest::util::is_view_helper_marker_include(&segs)
                    {
                        continue;
                    }
                    let resolved_id = resolver.namespace(arg.span, path).cloned().unwrap_or(id);
                    includes.push(resolved_id.clone());
                    mods.push(resolved_id);
                }
                if !mods.is_empty() {
                    body_events.push(MixinEvent::Include(expr.span, mods));
                }
            } else if method.as_str() == "extend" {
                let mut mods = Vec::new();
                for arg in args {
                    let ExprNode::Const { path } = &*arg.node else { continue };
                    mods.push(resolver.namespace(arg.span, path).cloned().unwrap_or_else(|| mixin_path_id(path)));
                }
                if !mods.is_empty() {
                    body_events.push(MixinEvent::Extend(expr.span, mods));
                }
            }
        }
        let loaded_events = loaded.get(&model.name).map(|v| v.as_slice()).unwrap_or(&[]);
        let mut explicit = Vec::new();
        let mut hooked = Vec::new();
        let mut ordered = Vec::new();
        let mut hook_inc = Vec::new();
        let mut installed = crate::det::HashSet::default();
        let mut resolved = crate::det::HashSet::default();
        replay_events(&body_events, &mut explicit, &mut hooked, &mut ordered, &mut hook_inc, &mut installed, &mut resolved);
        let body_had_hooks = !hooked.is_empty();
        let mut order_unknown = false;
        if !loaded_events.is_empty() {
            if body_had_hooks {
                let body_file = body_events.iter().map(MixinEvent::span).find(|s| !s.is_synthetic()).map(|s| s.file);
                let last_body_start = body_events.iter().map(MixinEvent::span).filter(|s| !s.is_synthetic()).map(|s| s.start).max();
                let loaded_after_body = body_file.is_some()
                    && loaded_events.iter().all(|ev| {
                        let s = ev.span();
                        !s.is_synthetic() && Some(s.file) == body_file && last_body_start.is_some_and(|last| s.start > last)
                    });
                if !loaded_after_body {
                    order_unknown = true;
                }
            }
            replay_events(loaded_events, &mut explicit, &mut hooked, &mut ordered, &mut hook_inc, &mut installed, &mut resolved);
        }
        includes.extend(explicit.iter().cloned());
        includes.extend(hooked.iter().cloned());
        includes.extend(hook_inc.iter().cloned());
        let info = classes.entry(model.name.clone()).or_default();
        info.class_method_extensions.extend(explicit);
        for module in hooked {
            push_unique(&mut info.hook_extensions, module);
        }
        if order_unknown {
            info.class_extension_order_unknown = true;
        } else {
            for module in ordered {
                push_unique(&mut info.ordered_class_extensions, module);
            }
        }
        info.class_side_hook_methods.extend(installed);
        info.unknown_class_side_hook |= crate::ingest::unconsumed_class_side_hook_excluding(&includes, app, &by_name, &resolved).is_some();
    }

    // Library classes: merge `includes` with `LibraryClass::calls` + `loaded` `extend`s.
    for class in &app.library_classes {
        let include_events: Vec<MixinEvent> =
            class.include_entries().map(|include| MixinEvent::Include(include.span, vec![include.module.clone()])).collect();
        let mut all_extends = extend_events(class.calls(), resolver);
        if let Some(more) = loaded.get(&class.name) {
            for ev in more {
                match ev {
                    MixinEvent::Extend(span, mods) => all_extends.push(MixinEvent::Extend(*span, mods.clone())),
                    MixinEvent::Include(_, _) => {}
                }
            }
        }
        let mut explicit = Vec::new();
        let mut hooked = Vec::new();
        let mut ordered = Vec::new();
        let mut hook_inc = Vec::new();
        let mut installed = crate::det::HashSet::default();
        let mut resolved = crate::det::HashSet::default();
        let mut order_unknown = false;
        if all_extends.is_empty() {
            replay_events(&include_events, &mut explicit, &mut hooked, &mut ordered, &mut hook_inc, &mut installed, &mut resolved);
        } else if include_events.is_empty() {
            replay_events(&all_extends, &mut explicit, &mut hooked, &mut ordered, &mut hook_inc, &mut installed, &mut resolved);
        } else {
            let can_order_by_span = include_events.iter().chain(&all_extends).all(|ev| !ev.span().is_synthetic())
                && {
                    let first_file = include_events[0].span().file;
                    include_events.iter().chain(&all_extends).all(|ev| ev.span().file == first_file)
                }
                && !include_events.iter().any(|inc| {
                    all_extends.iter().any(|ext| inc.span().start == ext.span().start)
                });
            if can_order_by_span {
                let mut merged: Vec<MixinEvent> = Vec::with_capacity(include_events.len() + all_extends.len());
                merged.extend(include_events);
                merged.extend(all_extends);
                merged.sort_by_key(|ev| ev.span().start);
                replay_events(&merged, &mut explicit, &mut hooked, &mut ordered, &mut hook_inc, &mut installed, &mut resolved);
            } else {
                let mut inc_hooked = Vec::new();
                let mut inc_ordered = Vec::new();
                replay_events(&include_events, &mut explicit, &mut inc_hooked, &mut inc_ordered, &mut hook_inc, &mut installed, &mut resolved);
                let mut ext_hooked = Vec::new();
                let mut ext_ordered = Vec::new();
                replay_events(&all_extends, &mut explicit, &mut ext_hooked, &mut ext_ordered, &mut hook_inc, &mut installed, &mut resolved);
                if inc_hooked.is_empty() {
                    ordered = ext_ordered;
                } else {
                    order_unknown = true;
                }
                for m in inc_hooked.into_iter().chain(ext_hooked) {
                    push_unique(&mut hooked, m);
                }
            }
        }
        let mut includes = class.cloned_includes();
        includes.extend(explicit.iter().cloned());
        includes.extend(hooked.iter().cloned());
        includes.extend(hook_inc.iter().cloned());
        let info = classes.entry(class.name.clone()).or_default();
        info.class_method_extensions.extend(explicit);
        for module in hooked {
            push_unique(&mut info.hook_extensions, module);
        }
        if order_unknown {
            info.class_extension_order_unknown = true;
        } else {
            for module in ordered {
                push_unique(&mut info.ordered_class_extensions, module);
            }
        }
        info.class_side_hook_methods.extend(installed);
        info.unknown_class_side_hook |= crate::ingest::unconsumed_class_side_hook_excluding(&includes, app, &by_name, &resolved).is_some();
    }
}

pub(crate) fn model_includes(model: &crate::dialect::Model) -> Vec<ClassId> {
    body_includes(&model.body)
}

/// The modules a model's body `prepend`s, in lookup order: their instance
/// methods sit AHEAD of the model's own (reaching them through `super`),
/// where an `include`d module's sit behind. Ruby prepends each statement's
/// modules ahead of everything already there, so the statements are read
/// oldest-first with each one's modules moved to the front, while a
/// multi-argument statement keeps its arguments in written order
/// (`prepend A, B` gives `[A, B, K]`).
///
/// A module already prepended by an earlier statement — or by an earlier
/// argument of the same one — is a no-op, as Ruby's `prepend_features`
/// leaves a module the ancestors already hold where it is: `prepend A;
/// prepend B; prepend A` is `[B, A, K]`, NOT `[A, B, K]` and not
/// `[A, B, A, K]`. Reading the statements newest-first cannot express
/// that (it would put the repeated A ahead of B), so the list is built in
/// source order.
pub(crate) fn model_prepends(model: &crate::dialect::Model) -> Vec<ClassId> {
    let mut out: Vec<ClassId> = Vec::new();
    for item in &model.body {
        let mut ahead: Vec<ClassId> = Vec::new();
        for id in mixes_in(std::slice::from_ref(item), "prepend", None) {
            if out.contains(&id) || ahead.contains(&id) {
                continue;
            }
            ahead.push(id);
        }
        ahead.extend(out);
        out = ahead;
    }
    out
}

/// The prepends this program WRITES back: a `prepend Concern` statement
/// the concern splice claimed and carried the module's `prepended do`
/// items from ([`crate::expr::CONCERN_PREPEND`]), so the emitted class
/// loads the module and says `prepend` in its body. A `prepend` the
/// splice did not claim names no module this program defines, and stays
/// the reported gap the lowering gives it.
///
/// One entry per source statement, arguments in written order: the emit
/// writes each entry as ONE statement: a multi-argument `prepend A, B`
/// split into two `prepend`s would give `[B, A, K]` instead of
/// `[A, B, K]`.
///
/// `concerns` is the set the splice resolved the statement against
/// ([`crate::App::concern_prepended_items`]), so a path written relative
/// to the model (`module Ns; class Post < ApplicationRecord; prepend
/// Audit`) names the module it resolved to there (`Ns::Audit`) rather
/// than the bare `Audit` its file does not define: the emitted `require`
/// loads the file that actually holds the module.
pub(crate) fn claimed_prepend_statements<V>(
    model: &crate::dialect::Model,
    concerns: &HashMap<ClassId, V>,
) -> Vec<Vec<ClassId>> {
    let mut out = Vec::new();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        if expr.decisions & crate::expr::CONCERN_PREPEND == 0 {
            continue;
        }
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if method.as_str() != "prepend" {
            continue;
        }
        let ids: Vec<ClassId> = args
            .iter()
            .filter_map(|arg| match &*arg.node {
                ExprNode::Const { path } => {
                    Some(crate::ingest::app::concern_named(model.name.0.as_str(), path, concerns))
                }
                _ => None,
            })
            .collect();
        if !ids.is_empty() {
            out.push(ids);
        }
    }
    out
}

/// The modules a model's body mixes in, in lookup order: the ones it
/// prepends, then the ones it includes. What an instance of the model
/// answers through a mixin, in the order Ruby asks them.
pub(crate) fn model_mixins(model: &crate::dialect::Model) -> Vec<ClassId> {
    let mut out = model_prepends(model);
    out.extend(model_includes(model));
    out
}

/// `model_includes` with relative mixin paths resolved from the model.
pub(crate) fn model_includes_in(
    model: &crate::dialect::Model,
    classes: &HashMap<ClassId, ()>,
) -> Vec<ClassId> {
    body_includes_in(&model.name, &model.body, classes)
}

/// The `include X` mixins a class body (a model's, or a concern's) names.
pub(crate) fn body_includes(body: &[ModelBodyItem]) -> Vec<ClassId> {
    includes_from_body(body, None)
}

/// Same walk as `body_includes`, with relative mixin paths resolved from
/// `owner` the way Ruby binds them.
pub(crate) fn body_includes_in(
    owner: &ClassId,
    body: &[ModelBodyItem],
    classes: &HashMap<ClassId, ()>,
) -> Vec<ClassId> {
    includes_from_body(body, Some((owner, classes)))
}

fn includes_from_body(
    body: &[ModelBodyItem],
    resolve: Option<(&ClassId, &HashMap<ClassId, ()>)>,
) -> Vec<ClassId> {
    mixes_in(body, "include", resolve)
}

/// The `method X` mixins a class body names, with the framework marker
/// mixins dropped (see [`includes_from_body`]).
fn mixes_in(
    body: &[ModelBodyItem],
    method_wanted: &str,
    resolve: Option<(&ClassId, &HashMap<ClassId, ()>)>,
) -> Vec<ClassId> {
    let mut out = Vec::new();
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if method.as_str() != method_wanted {
            continue;
        }
        for arg in args {
            if let ExprNode::Const { path } = &*arg.node {
                // Framework MARKER mixins — `ActiveModel::*`,
                // `ActionView::Helpers::*` — drop here, in the single
                // shared home feeding every MODEL's `lc.includes`,
                // keeping real app mixins (`include IntervalHelper`)
                // intact. See `is_framework_marker_include` for what
                // supplies each family instead; the library-class twin
                // calls the same predicate from ingest's decl walk.
                let id = match resolve {
                    Some((owner, classes)) => mixin_target(
                        owner,
                        path,
                        arg.decisions & crate::expr::RESOLVED_MIXIN != 0,
                        classes,
                    ),
                    None => mixin_path_id(path),
                };
                let segs: Vec<&str> = id.0.as_str().split("::").collect();
                if crate::ingest::util::is_active_model_marker_include(&segs)
                    || crate::ingest::util::is_view_helper_marker_include(&segs)
                {
                    continue;
                }
                out.push(id);
            }
        }
    }
    out
}

/// The names of the writers (`def x=`) some of a model's records answer and the model itself does not define: a module it
/// mixes in, a class it inherits from, or a subclass of it, which inherits its constructor, does.
pub(crate) fn writers_from_elsewhere(app: &App) -> HashMap<ClassId, HashSet<Symbol>> {
    use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, MethodVisibility};
    let index = SourceMethodIndex::new(app);
    let written = |m: &MethodDef| {
        let own = m.receiver == MethodReceiver::Instance
            && m.visibility == MethodVisibility::Public
            && matches!(m.kind, AccessorKind::Method)
            && !m.name_span.is_synthetic();
        let base = m.name.as_str().strip_suffix('=').filter(|_| own)?;
        base.chars().all(|c| c.is_alphanumeric() || c == '_').then(|| Symbol::from(base))
    };
    let mut out: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
    for owner in app.models.iter().map(|m| &m.name).chain(app.library_classes.iter().filter(|c| !c.is_module).map(|c| &c.name)) {
        let mut models: Vec<ClassId> = Vec::new();
        let mut found: HashSet<Symbol> = HashSet::default();
        let mut seen: HashSet<ClassId> = HashSet::default();
        let mut pending = vec![owner.clone()];
        while let Some(class) = pending.pop() {
            if !seen.insert(class.clone()) {
                continue;
            }
            let Some(decls) = index.by_name.get(&class) else { continue };
            if let Some(i) = decls.model {
                let model = &app.models[i];
                if class != *owner {
                    found.extend(model.methods().filter_map(written));
                }
                pending.extend(model.parent.iter().map(|parent| stored_target(&class, parent, &index.classes)));
                pending.extend(model_includes_in(model, &index.classes));
                pending.extend(mixes_in(&model.body, "prepend", Some((&model.name, &index.classes))));
                models.push(class);
                continue;
            }
            for &i in &decls.library {
                let lc = &app.library_classes[i];
                found.extend(lc.methods().filter_map(written));
                pending.extend(lc.parent.iter().map(|parent| stored_target(&class, parent, &index.classes)));
                pending.extend(lc.includes().map(|include| stored_target(&class, include, &index.classes)));
                for call in lc.calls() {
                    let ExprNode::Send { recv: None, method, args, .. } = &*call.node else { continue };
                    if method.as_str() == "prepend" {
                        pending.extend(args.iter().filter_map(|arg| match &*arg.node {
                            ExprNode::Const { path } => Some(stored_target(&class, &mixin_path_id(path), &index.classes)),
                            _ => None,
                        }));
                    }
                }
            }
        }
        if !found.is_empty() {
            for model in models {
                out.entry(model).or_default().extend(found.iter().cloned());
            }
        }
    }
    out
}

/// Each library module that includes another, with every module it reaches so.
pub(crate) fn modules_included_by_modules(app: &App) -> Vec<(ClassId, Vec<ClassId>)> {
    let classes = source_class_names(app);
    let mut includes: BTreeMap<String, Vec<ClassId>> = BTreeMap::new();
    for lc in app.library_classes.iter().filter(|c| c.is_module) {
        let targets: Vec<ClassId> = lc.includes().map(|include| stored_target(&lc.name, include, &classes)).collect();
        if !targets.is_empty() {
            includes.entry(lc.name.0.as_str().to_string()).or_default().extend(targets);
        }
    }
    let reach = |module: &str| {
        let mut reached: Vec<ClassId> = Vec::new();
        let mut pending: Vec<ClassId> = includes[module].clone();
        while let Some(next) = pending.pop() {
            if next.0.as_str() == module || reached.contains(&next) {
                continue;
            }
            pending.extend(includes.get(next.0.as_str()).into_iter().flatten().cloned());
            reached.push(next);
        }
        reached
    };
    includes.keys().map(|module| (ClassId(Symbol::from(module.as_str())), reach(module))).collect()
}

fn source_class_names(app: &App) -> HashMap<ClassId, ()> {
    app.models
        .iter()
        .map(|model| (model.name.clone(), ()))
        .chain(app.library_classes.iter().map(|class| (class.name.clone(), ())))
        .collect()
}

/// Whether an application-defined instance method is available on a source
/// class through its own definition, parent chain, or included modules.
pub(crate) fn source_instance_method(app: &App, owner: &ClassId, name: &str) -> bool {
    SourceMethodIndex::new(app).instance_method(owner, name)
}

/// The class-side twin: a `def self.<name>` (or `class << self` def) on the
/// class or its superclass chain. Included modules contribute instance
/// methods only, so they are not walked here.
pub(crate) fn source_class_method(app: &App, owner: &ClassId, name: &str) -> bool {
    SourceMethodIndex::new(app).class_method(owner, name)
}

/// [`source_instance_method`] / [`source_class_method`] answered from
/// indexes built once, for callers that ask per class or per bare call.
/// A query is "does any class reachable from `owner` (itself, its parents,
/// and, instance side only, its includes) define `name` on this side",
/// so the answer per `(owner, side)` is one set of names, computed on the
/// first ask and shared by every later one.
pub(crate) struct SourceMethodIndex<'a> {
    app: &'a App,
    classes: HashMap<ClassId, ()>,
    /// Class name -> the first model of that name (the one a lookup uses,
    /// ignoring any library class beside it), and every library class
    /// declaration of it.
    by_name: HashMap<&'a ClassId, SourceDecls>,
    reachable: std::cell::RefCell<HashMap<(ClassId, bool), std::rc::Rc<HashSet<Symbol>>>>,
}

#[derive(Default)]
struct SourceDecls {
    model: Option<usize>,
    library: Vec<usize>,
}

impl<'a> SourceMethodIndex<'a> {
    pub fn new(app: &'a App) -> Self {
        let mut by_name: HashMap<&ClassId, SourceDecls> = HashMap::default();
        for (i, model) in app.models.iter().enumerate() {
            let decls = by_name.entry(&model.name).or_default();
            if decls.model.is_none() {
                decls.model = Some(i);
            }
        }
        for (i, class) in app.library_classes.iter().enumerate() {
            by_name.entry(&class.name).or_default().library.push(i);
        }
        Self { app, classes: source_class_names(app), by_name, reachable: Default::default() }
    }

    pub fn instance_method(&self, owner: &ClassId, name: &str) -> bool {
        self.method(owner, name, crate::dialect::MethodReceiver::Instance)
    }

    pub fn class_method(&self, owner: &ClassId, name: &str) -> bool {
        self.method(owner, name, crate::dialect::MethodReceiver::Class)
    }

    fn method(&self, owner: &ClassId, name: &str, side: crate::dialect::MethodReceiver) -> bool {
        let instance = side == crate::dialect::MethodReceiver::Instance;
        let key = (owner.clone(), instance);
        if let Some(names) = self.reachable.borrow().get(&key) {
            return names.contains(&Symbol::from(name));
        }
        let names = std::rc::Rc::new(self.reachable_names(owner, side));
        let found = names.contains(&Symbol::from(name));
        self.reachable.borrow_mut().insert(key, names);
        found
    }

    /// Every `side` method name defined on `owner` or a class it reaches.
    fn reachable_names(&self, owner: &ClassId, side: crate::dialect::MethodReceiver) -> HashSet<Symbol> {
        let walk_includes = side == crate::dialect::MethodReceiver::Instance;
        let mut names = HashSet::default();
        let mut seen: HashSet<ClassId> = HashSet::default();
        let mut pending = vec![owner.clone()];
        while let Some(class) = pending.pop() {
            if !seen.insert(class.clone()) {
                continue;
            }
            let Some(decls) = self.by_name.get(&class) else { continue };
            if let Some(i) = decls.model {
                let model = &self.app.models[i];
                names.extend(model.methods().filter(|m| m.receiver == side).map(|m| m.name.clone()));
                pending.extend(model.parent.iter().map(|parent| stored_target(&class, parent, &self.classes)));
                if walk_includes {
                    pending.extend(model_includes_in(model, &self.classes));
                }
                continue;
            }
            for &i in &decls.library {
                let lc = &self.app.library_classes[i];
                names.extend(lc.methods().filter(|m| m.receiver == side).map(|m| m.name.clone()));
                pending.extend(lc.parent.iter().map(|parent| stored_target(&class, parent, &self.classes)));
                if walk_includes {
                    pending.extend(lc.includes().map(|include| stored_target(&class, include, &self.classes)));
                }
            }
        }
        names
    }
}

#[cfg(test)]
mod controller_meta_cache_tests {
    use super::*;

    #[test]
    fn a_reopening_does_not_erase_cached_concern_ivar_bindings() {
        let tree = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
            ("app/controllers/concerns/memoized.rb", "module Memoized\n  def token\n    @token ||= \"ready\"\n  end\nend\n"),
            ("app/controllers/cache_controller.rb", "class CacheController < ActionController::Base\n  include Memoized\n  def show\n    token\n  end\nend\n"),
        ]
        .into_iter()
        .map(|(path, source)| (std::path::PathBuf::from(path), source.as_bytes().to_vec()))
        .collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let mut reopening = app.controllers.iter().find(|c| c.name.0.as_str() == "CacheController").unwrap().clone();
        reopening.parent = None;
        reopening.parent_span = Default::default();
        reopening.body.clear();
        app.controllers.push(reopening);
        let mut analyzer = Analyzer::new(&app);
        analyzer.analyze(&mut app);
        let (bindings, bodies) = &analyzer.controller_action_meta_cache[&ClassId("CacheController".into())];
        assert_eq!(bindings.get(&Symbol::from("token")).and_then(|b| b.get(&Symbol::from("token"))), Some(&Ty::Str));
        assert!(bodies.contains_key(&Symbol::from("token")));
        assert!(bodies.contains_key(&Symbol::from("show")));
    }
}

#[cfg(test)]
mod source_method_index_tests {
    use super::*;
    use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, ModelBodyItem};

    /// The walk `SourceMethodIndex` replaced: one recursive search per ask,
    /// short-circuiting on the first definition found.
    fn scan(app: &App, owner: &ClassId, name: &str, side: MethodReceiver) -> bool {
        let classes = source_class_names(app);
        fn lookup(
            app: &App,
            owner: &ClassId,
            name: &str,
            side: MethodReceiver,
            seen: &mut BTreeSet<ClassId>,
            classes: &HashMap<ClassId, ()>,
        ) -> bool {
            if !seen.insert(owner.clone()) {
                return false;
            }
            let walk_includes = side == MethodReceiver::Instance;
            if let Some(model) = app.models.iter().find(|model| &model.name == owner) {
                if model.methods().any(|method| method.receiver == side && method.name.as_str() == name) {
                    return true;
                }
                return model.parent.as_ref().is_some_and(|parent| {
                    lookup(app, &stored_target(owner, parent, classes), name, side, seen, classes)
                }) || (walk_includes
                    && model_includes_in(model, classes)
                        .iter()
                        .any(|include| lookup(app, include, name, side, seen, classes)));
            }
            app.library_classes.iter().filter(|class| &class.name == owner).any(|class| {
                class.methods().any(|method| method.receiver == side && method.name.as_str() == name)
                    || class.parent.as_ref().is_some_and(|parent| {
                        lookup(app, &stored_target(owner, parent, classes), name, side, seen, classes)
                    })
                    || (walk_includes
                        && class.includes().any(|include| {
                            lookup(app, &stored_target(owner, include, classes), name, side, seen, classes)
                        }))
            })
        }
        lookup(app, owner, name, side, &mut BTreeSet::new(), &classes)
    }

    fn id(name: &str) -> ClassId {
        ClassId(Symbol::from(name))
    }

    /// An app whose classes cover every branch of the walk: a parent chain,
    /// an include, a relative include, a parent cycle, a class declared
    /// twice (a reopen), and a model that shares a name with a library class.
    fn app_with_hierarchy() -> App {
        let mut app = crate::ingest::ingest_app(crate::fixtures::real_blog()).expect("ingest");
        let method = |name: &str, receiver: MethodReceiver| MethodDef {
            name: Symbol::from(name),
            receiver,
            visibility: crate::dialect::MethodVisibility::Public,
            params: Vec::new(),
            unsupported_formals: None,
            has_anonymous_block: false,
            block_param: None,
            name_span: crate::span::Span::synthetic(),
            body: Expr::new(crate::span::Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
            signature: None,
            effects: crate::effect::EffectSet::pure(),
            enclosing_class: None,
            kind: crate::dialect::AccessorKind::default(),
            is_async: false,
            mutates_self: false,
        };
        let class = |name: &str, parent: Option<&str>, includes: &[&str], methods: Vec<MethodDef>| LibraryClass {
            parent: parent.map(id),
            ran: crate::class_body::ClassBody::of_includes(includes.iter().map(|i| id(i)).map(crate::dialect::Include::generated)),
            ..LibraryClass::new(id(name))
        }.with_methods(methods);
        use MethodReceiver::{Class, Instance};
        app.library_classes.extend([
            class("Walk::Base", None, &[], vec![method("base_i", Instance), method("base_c", Class)]),
            class("Walk::Mixin", None, &["Walk::Nested"], vec![method("mixin_i", Instance), method("mixin_c", Class)]),
            class("Walk::Nested", None, &[], vec![method("nested_i", Instance)]),
            class("Walk::Child", Some("Walk::Base"), &["Walk::Mixin"], vec![method("child_i", Instance)]),
            class("Walk::Child", None, &[], vec![method("reopened_i", Instance), method("reopened_c", Class)]),
            // `Mixin` is written relative to `Walk::Scoped` and resolves to `Walk::Mixin`.
            class("Walk::Scoped", None, &["Mixin"], vec![]),
            class("Walk::LoopA", Some("Walk::LoopB"), &[], vec![method("loop_a", Instance)]),
            class("Walk::LoopB", Some("Walk::LoopA"), &[], vec![method("loop_b", Class)]),
            class("Walk::Both", Some("Walk::Base"), &[], vec![method("library_i", Instance)]),
        ]);
        let mut model = app.models[0].clone();
        model.name = id("Walk::Both");
        model.parent = Some(id("Walk::Child"));
        model.body = vec![ModelBodyItem::Method {
            method: method("model_i", Instance),
            leading_comments: Vec::new(),
            leading_blank_line: false,
        }];
        app.models.push(model);
        app
    }

    #[test]
    fn index_answers_match_the_per_ask_scan() {
        let app = app_with_hierarchy();
        let mut names: BTreeSet<String> = ["absent", "new", "save"].iter().map(|n| n.to_string()).collect();
        names.extend(app.models.iter().flat_map(|m| m.methods().map(|d| d.name.as_str().to_string())));
        names.extend(
            app.library_classes.iter().flat_map(|c| c.methods().map(|d| d.name.as_str().to_string())),
        );
        let owners: BTreeSet<ClassId> = app
            .models
            .iter()
            .map(|m| m.name.clone())
            .chain(app.library_classes.iter().map(|c| c.name.clone()))
            .chain([id("Unregistered")])
            .collect();
        let index = SourceMethodIndex::new(&app);
        let mut hits = 0;
        // Ask twice: the second round answers from the memoized sets.
        for _ in 0..2 {
            for owner in &owners {
                for name in &names {
                    let instance = scan(&app, owner, name, MethodReceiver::Instance);
                    let class = scan(&app, owner, name, MethodReceiver::Class);
                    assert_eq!(index.instance_method(owner, name), instance, "{owner:?}#{name}");
                    assert_eq!(index.class_method(owner, name), class, "{owner:?}.{name}");
                    assert_eq!(source_instance_method(&app, owner, name), instance);
                    assert_eq!(source_class_method(&app, owner, name), class);
                    hits += usize::from(instance) + usize::from(class);
                }
            }
        }
        // The hierarchy above is walked, not skipped: a model reaches its
        // parent's reopened declaration and the include's nested include.
        assert!(index.instance_method(&id("Walk::Both"), "reopened_i"));
        assert!(index.instance_method(&id("Walk::Both"), "base_i"));
        assert!(!index.instance_method(&id("Walk::Both"), "library_i"));
        assert!(index.instance_method(&id("Walk::Child"), "nested_i"));
        assert!(index.instance_method(&id("Walk::Scoped"), "mixin_i"));
        assert!(!index.class_method(&id("Walk::Scoped"), "mixin_c"));
        assert!(index.class_method(&id("Walk::LoopA"), "loop_b"));
        assert!(hits > 0);
    }
}

/// A mixin path as Ruby binds it. A rooted path, and a path
/// `written_names` already resolved, stay as stored. A per-file ingest
/// still has the source spelling (`Concerns::Reloading`, or `Helpers`
/// while a nearer `Helpers` is also registered), so that one is resolved
/// from the owner's scope.
fn mixin_target(
    owner: &ClassId,
    path: &[crate::ident::Symbol],
    resolved: bool,
    classes: &HashMap<ClassId, ()>,
) -> ClassId {
    let rooted = path.first().is_some_and(|head| head.as_str().is_empty());
    let written = mixin_path_id(path);
    if rooted || resolved {
        return written;
    }
    body::lexical_class(&written, owner.0.as_str(), classes).unwrap_or(written)
}

/// A stored superclass or library-class include. Registered names are
/// Rubydex's answer (or a real class id). An unregistered relative name
/// is resolved from `scope`.
fn stored_target(scope: &ClassId, written: &ClassId, classes: &HashMap<ClassId, ()>) -> ClassId {
    if classes.contains_key(written) {
        written.clone()
    } else {
        body::lexical_class(written, scope.0.as_str(), classes).unwrap_or_else(|| written.clone())
    }
}

/// What each key of a bare `**h` may hold: `V` of a `Hash[Symbol, V]`, nothing yet while `h` is pending, anything otherwise.
fn packet_values(ty: Option<&Ty>) -> Ty {
    match ty {
        Some(Ty::Hash { value, .. }) => (**value).clone(),
        None | Some(Ty::Var { .. }) => Ty::Var { var: crate::ident::TyVar(0) },
        Some(_) => Ty::Untyped,
    }
}

/// `**{k: v, …}.merge(h)`, `h` a `Hash[Symbol, V]` and the literal's
/// keys all symbols: the literal's pairs, and `V`. Ingest writes
/// `f(k: v, **h)` this way. A bare `**h` stays unplaced, as before: its
/// keys are not known at the call.
fn keyword_splat(value: &Expr) -> Option<(Vec<(Symbol, Ty)>, Ty)> {
    let symbol_values = |ty: &Option<Ty>| match ty {
        Some(Ty::Hash { key, value }) if matches!(**key, Ty::Sym) => Some((**value).clone()),
        _ => None,
    };
    if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*value.node {
        if method.as_str() == "merge" {
            let (ExprNode::Hash { entries, .. }, [other]) = (&*recv.node, args.as_slice()) else {
                return None;
            };
            let mut pairs = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: k } } = &*k.node else {
                    return None;
                };
                pairs.push((k.clone(), v.ty.clone().unwrap_or(Ty::Var { var: crate::ident::TyVar(0) })));
            }
            return Some((pairs, symbol_values(&other.ty)?));
        }
    }
    None
}

// Keyed by side, not by `(class, name)`: `def self.get` and `def get` are two methods whose rows must not mix.
pub(super) type ParamKey = (ClassId, Symbol, MethodReceiver);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SiteRecv {
    Instance,
    Class,
    // Not `Class`: `x.class` also reaches class methods a gem defines, which no `def` here owns.
    DotClass,
}

/// Where Ruby looks for a method of each class that includes a module, nearest first: its own `def`s, its modules' with
/// the last included first, then its parent's.
struct ModuleHosts<'a> {
    lookups: Vec<Vec<&'a ClassId>>,
    by_module: HashMap<&'a ClassId, Vec<usize>>,
    /// Every method name the app defines: most calls a module leaves to its host are a library's.
    names: crate::det::HashSet<&'a Symbol>,
}

impl ModuleHosts<'_> {
    /// The `def`s a module's call on its own `self` reaches when it defines none itself: in each class that includes
    /// it, the nearest one (aasm's persistence module calls a method its ORM module defines). A class that overrides the
    /// calling method counts too: its `super` runs the module's, and a type too wide is safe where one too narrow is not.
    fn answers(&self, defined: &HashSet<ParamKey>, module: &ClassId, method: &Symbol) -> Vec<ParamKey> {
        if !self.names.contains(method) {
            return Vec::new();
        }
        let nearest = |lookup: &Vec<&ClassId>, name: &Symbol| {
            lookup.iter().map(|owner| ((*owner).clone(), name.clone(), MethodReceiver::Instance)).find(|key| defined.contains(key))
        };
        let hosts = self.by_module.get(module).into_iter().flatten().map(|i| &self.lookups[*i]);
        let found: BTreeSet<ParamKey> = hosts
            .filter_map(|lookup| nearest(lookup, method))
            .collect();
        found.into_iter().collect()
    }
}

/// The last field names the enclosing `def` of a call on its own `self`: a subclass that redefines it never runs this call.
type SendSite = (ClassId, Symbol, Vec<Ty>, SiteKeywords, SiteRecv, Option<Symbol>);

/// One unification work item's send sites, and the targets it calls
/// ([`called_targets`]).
#[derive(Default)]
struct OwnedSites {
    sites: Vec<SendSite>,
    targets: Vec<(ClassId, Symbol)>,
}

/// The `(receiver class, method)` pairs one body calls, each once, for
/// `callers_by_target`. Keyed by the class the receiver typed to rather
/// than by the class whose `def` the call reaches, because that is the
/// key the walk in `dirty_classes_for_retype` can resolve: dispatch
/// chases the receiver's own chain, and so does the frontier.
///
/// View and seed trees walked under [`UnifyScope::WithViews`] still
/// contribute param observations, but their sends have no owning
/// production [`ClassId`] and are intentionally not passed here —
/// absorb dirty narrowing is production-class only today.
///
/// A class's calls to ITSELF are dropped: when its own answer moves it
/// is already dirty, and implicit-self sends are most of what a body
/// contains.
fn called_targets(caller: &ClassId, sites: &[SendSite]) -> Vec<(ClassId, Symbol)> {
    let mut seen: crate::det::HashSet<(&ClassId, &Symbol)> = crate::det::HashSet::default();
    let mut targets = Vec::new();
    for (class_id, method, _, _, _, _) in sites {
        if class_id == caller || *class_id == unknown_receiver() || !seen.insert((class_id, method)) {
            continue;
        }
        targets.push((class_id.clone(), method.clone()));
    }
    targets
}

/// A call's trailing keyword arguments as `collect_send_sites` saw them.
#[derive(Clone, Debug, PartialEq)]
struct SiteKeywords {
    /// The last argument is the keyword group (`k: v` or `**splat`).
    group: bool,
    /// How many arguments are positional, where no splat or forwarded list hides the count.
    positional: Option<usize>,
    /// Its `key: value` pairs, by name; empty when any key is not a
    /// literal symbol (a `**splat` included).
    keys: Vec<(Symbol, Ty)>,
    /// `**{k: v}.merge(h)` with `h: Hash[Symbol, V]`: `V`, the most any
    /// keyword the literal does not name can receive. `keys` then holds
    /// the literal's pairs.
    splat: Option<Ty>,
    /// The opaque final `**` can override the explicit pairs, so they are
    /// not type evidence for the receiving named parameters.
    anonymous_forward: bool,
    /// Not open slots themselves: a caller's own untyped parameter opens the slot it is handed to only once it is open.
    forwarded: Vec<(usize, (ParamKey, usize))>,
    loose: LooseArgs,
}

impl SiteKeywords {
    /// Not `==`: which of the caller's parameters an argument is says nothing of what the callee takes.
    fn passes_as(&self, other: &Self) -> bool {
        let of = |k: &Self| (k.group, k.positional, k.anonymous_forward);
        of(self) == of(other)
            && self.keys == other.keys
            && self.splat == other.splat
            && self.loose.untyped == other.loose.untyped
            && self.loose.elements == other.loose.elements
    }
}

#[derive(Clone, Debug, PartialEq)]
enum ArgAt {
    Position(usize),
    Key(Symbol),
    From(usize),
    AnyKey,
}

// Not read off the site's types: a template's untyped argument is masked out of those for the join.
#[derive(Clone, Debug, Default, PartialEq)]
struct LooseArgs {
    untyped: Vec<ArgAt>,
    elements: Vec<ArgAt>,
    passed: Vec<(ArgAt, (ParamKey, usize))>,
}

impl LooseArgs {
    fn is_empty(&self) -> bool {
        self.untyped.is_empty() && self.elements.is_empty() && self.passed.is_empty()
    }

    fn sent(&self) -> Self {
        fn shift(at: &ArgAt) -> Option<ArgAt> {
            Some(match at {
                ArgAt::Position(i) => ArgAt::Position(i.checked_sub(1)?),
                ArgAt::From(i) => ArgAt::From(i.checked_sub(1)?),
                keyword => keyword.clone(),
            })
        }
        Self {
            untyped: self.untyped.iter().filter_map(shift).collect(),
            elements: self.elements.iter().filter_map(shift).collect(),
            passed: self.passed.iter().filter_map(|(at, from)| Some((shift(at)?, from.clone()))).collect(),
        }
    }
}

fn loose_args(args: &[Expr], own: Option<&ParamKey>, params: &[Symbol]) -> LooseArgs {
    // Not an empty literal's: `[]` holds no element of an unknown type.
    fn untyped(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Array { elements, .. } => elements.iter().any(untyped),
            ExprNode::Hash { entries, .. } => entries.iter().any(|(k, v)| untyped(k) || untyped(v)),
            ExprNode::Splat { value } => untyped_values(value),
            _ => e.ty.as_ref().is_none_or(leaves_unknown),
        }
    }
    fn untyped_values(e: &Expr) -> bool {
        match (&*e.node, e.ty.as_ref()) {
            (ExprNode::Array { .. } | ExprNode::Hash { .. }, _) => untyped(e),
            (_, Some(Ty::Array { elem: values } | Ty::Hash { value: values, .. })) => leaves_unknown(values),
            (_, Some(Ty::Tuple { elems })) => elems.iter().any(leaves_unknown),
            _ => true,
        }
    }
    let mut out = LooseArgs::default();
    let note = |out: &mut LooseArgs, at: ArgAt, value: &Expr| {
        let param = match &*value.node {
            ExprNode::Var { name, .. } => own.and_then(|own| Some((own.clone(), params.iter().position(|p| p == name)?))),
            _ => None,
        };
        let loose = match at {
            ArgAt::From(_) | ArgAt::AnyKey => untyped_values(value),
            // Not a caller's parameter still pending: what reaches the caller says.
            _ => untyped(value) && !(param.is_some() && matches!(value.ty, None | Some(Ty::Var { .. }))),
        };
        if loose && matches!((&at, &*value.node), (ArgAt::Position(_) | ArgAt::Key(_), ExprNode::Array { .. } | ExprNode::Hash { .. })) {
            out.elements.push(at);
        } else if loose {
            out.untyped.push(at);
        } else if let Some(param) = param {
            out.passed.push((at, param));
        }
    };
    for (i, arg) in args.iter().enumerate() {
        match &*arg.node {
            ExprNode::Splat { value } => {
                note(&mut out, ArgAt::From(i), value);
                // The positions past it depend on its length.
                args[i + 1..].iter().filter(|a| !matches!(&*a.node, ExprNode::Hash { kwargs: true, .. } | ExprNode::KeywordSplat { .. })).for_each(|a| note(&mut out, ArgAt::From(i), a));
                if let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node) {
                    entries.iter().for_each(|(k, v)| note(&mut out, key_at(k), v));
                }
                break;
            }
            ExprNode::Hash { entries, kwargs: true } => entries.iter().for_each(|(k, v)| note(&mut out, key_at(k), v)),
            ExprNode::KeywordSplat { value } => match keyword_splat(value) {
                Some((pairs, rest)) => {
                    if leaves_unknown(&rest) {
                        out.untyped.push(ArgAt::AnyKey);
                    }
                    out.untyped.extend(pairs.into_iter().filter(|(_, t)| leaves_unknown(t)).map(|(k, _)| ArgAt::Key(k)));
                    break;
                }
                None => note(&mut out, ArgAt::AnyKey, value),
            },
            ExprNode::ForwardKeywords | ExprNode::ForwardKeywordsWithPairs { .. } => out.untyped.push(ArgAt::AnyKey),
            ExprNode::ForwardArgs => out.untyped.extend([ArgAt::From(i), ArgAt::AnyKey]),
            _ => note(&mut out, ArgAt::Position(i), arg),
        }
    }
    out
}

fn super_args(args: Option<&[Expr]>, own: &ParamKey, params: &[crate::dialect::Param]) -> (usize, LooseArgs) {
    if let Some(args) = args {
        let names: Vec<Symbol> = params.iter().map(|p| p.name.clone()).collect();
        let keywords = |a: &&Expr| matches!(&*a.node, ExprNode::Hash { kwargs: true, .. } | ExprNode::KeywordSplat { .. });
        return (args.iter().filter(|a| !keywords(a)).count(), loose_args(args, Some(own), &names));
    }
    let mut out = LooseArgs::default();
    let mut positional = 0;
    for (i, p) in params.iter().enumerate() {
        let at = match p.ty_kind() {
            ParamKind::Required | ParamKind::Optional => ArgAt::Position(positional),
            ParamKind::Rest => ArgAt::From(positional),
            ParamKind::Keyword { .. } => ArgAt::Key(p.name.clone()),
            ParamKind::KeywordRest => ArgAt::AnyKey,
            ParamKind::Block => continue,
        };
        positional += usize::from(matches!(at, ArgAt::Position(_)));
        out.passed.push((at, (own.clone(), i)));
    }
    (positional, out)
}

fn key_at(key: &Expr) -> ArgAt {
    match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value } } => ArgAt::Key(value.clone()),
        _ => ArgAt::AnyKey,
    }
}

// Not `OpenSlots`' own: those are pinned, which retypes the body and what it emits.
#[derive(Default)]
struct SidecarSlots {
    wanted: bool,
    slots: BTreeSet<(ParamKey, usize)>,
    elements: BTreeSet<(ParamKey, usize)>,
    passes: BTreeSet<((ParamKey, usize), (ParamKey, usize))>,
    folds: BTreeSet<(ParamKey, ParamKey)>,
}

impl SidecarSlots {
    fn extend(&mut self, other: Self) {
        self.slots.extend(other.slots);
        self.elements.extend(other.elements);
        self.passes.extend(other.passes);
    }

    fn note(&mut self, key: &ParamKey, slots: Option<&[(Symbol, ParamKind)]>, positional: usize, loose: &LooseArgs) {
        for at in &loose.untyped {
            self.slots.extend(bound_slots(slots, positional, at).into_iter().map(|i| (key.clone(), i)));
        }
        for at in &loose.elements {
            self.elements.extend(bound_slots(slots, positional, at).into_iter().map(|i| (key.clone(), i)));
        }
        for (at, from) in &loose.passed {
            self.passes.extend(bound_slots(slots, positional, at).into_iter().map(|i| (from.clone(), (key.clone(), i))));
        }
    }

    fn settle(&mut self) {
        let Self { slots, elements, passes, folds, .. } = self;
        for marked in [slots, elements] {
            loop {
                let folded = folds.iter().flat_map(|(from, to)| marked.range((from.clone(), 0)..=(from.clone(), usize::MAX)).map(|(_, i)| (to.clone(), *i)));
                let passed = passes.iter().filter(|(from, _)| marked.contains(from)).map(|(_, to)| to.clone());
                let reached: Vec<(ParamKey, usize)> = folded.chain(passed).filter(|at| !marked.contains(at)).collect();
                if reached.is_empty() {
                    break;
                }
                marked.extend(reached);
            }
        }
    }
}

fn bound_slots(slots: Option<&[(Symbol, ParamKind)]>, positional: usize, at: &ArgAt) -> Vec<usize> {
    let Some(slots) = slots else {
        return match at {
            ArgAt::Position(i) => vec![*i],
            _ => Vec::new(),
        };
    };
    let of = |want: &dyn Fn(&ParamKind) -> bool| -> Vec<usize> { slots.iter().enumerate().filter(|(_, (_, kind))| want(kind)).map(|(i, _)| i).collect() };
    let rest = slots.iter().position(|(_, kind)| matches!(kind, ParamKind::Rest));
    let listed = of(&|kind| matches!(kind, ParamKind::Required | ParamKind::Optional));
    let after = listed.iter().filter(|i| rest.is_some_and(|rest| **i > rest)).count();
    let bound = |i: usize| {
        let ahead = listed.len() - after;
        if i < ahead {
            return Some(listed[i]);
        }
        let from_end = positional.saturating_sub(i);
        if (1..=after).contains(&from_end) { Some(listed[listed.len() - from_end]) } else { rest }
    };
    match at {
        ArgAt::Position(i) => bound(*i).into_iter().collect(),
        ArgAt::From(i) => listed.iter().copied().skip(*i).chain(rest).collect(),
        ArgAt::Key(key) => {
            // By name alone too: ingest flattens some keywords into positionals with a default.
            let named = slots.iter().position(|(name, kind)| name == key && !matches!(kind, ParamKind::Rest | ParamKind::KeywordRest | ParamKind::Block));
            named.or_else(|| slots.iter().position(|(_, kind)| matches!(kind, ParamKind::KeywordRest))).into_iter().collect()
        }
        ArgAt::AnyKey => of(&|kind| matches!(kind, ParamKind::Keyword { .. } | ParamKind::KeywordRest)),
    }
}

#[derive(Default)]
struct OpenSlots {
    slots: BTreeSet<(ParamKey, usize)>,
    forwards: BTreeSet<((ParamKey, usize), (ParamKey, usize))>,
    sidecar: SidecarSlots,
}

impl OpenSlots {
    fn follow_forwards(&mut self) -> bool {
        let before = self.slots.len();
        loop {
            let reached: Vec<(ParamKey, usize)> =
                self.forwards.iter().filter(|(from, to)| self.slots.contains(from) && !self.slots.contains(to)).map(|(_, to)| to.clone()).collect();
            if reached.is_empty() {
                return self.slots.len() != before;
            }
            self.slots.extend(reached);
        }
    }
}

/// [`Analyzer::param_shapes`]: each key's shape, and the keys whose
/// `def`s disagree, kept apart so a missing shape is not read as a
/// missing `def`.
#[derive(Debug, Default, PartialEq)]
struct ParamShapes {
    by_key: HashMap<ParamKey, ParamShape>,
    /// Two `def`s of the key whose shapes differ: no shape, but a `def`.
    poisoned: BTreeSet<ParamKey>,
    /// The parameters that were keywords in the source (`Param::keyword`
    /// or `Param::from_keyword`), for the models', library classes' and
    /// test modules' `def`s; `None` when two `def`s of a key disagree.
    keyword_named: HashMap<ParamKey, Option<BTreeSet<Symbol>>>,
    /// The constructors of the structs [`crate::app::App::struct_constants_kept`] names, as a call of keywords alone
    /// reads them: Ruby binds each to the member it names, unless `keyword_init: false` is written out.
    struct_keywords: HashMap<ParamKey, ParamShape>,
}

impl ParamShapes {
    fn get(&self, key: &ParamKey) -> Option<&ParamShape> {
        self.by_key.get(key)
    }
}

/// A method's declared parameter slots, in declaration order, as
/// `place_keyword_args` reads them.
#[derive(Debug, PartialEq)]
struct ParamShape {
    slots: Vec<(Symbol, ParamKind)>,
    /// True when every keyword in `slots` is still declared a keyword,
    /// so a call's key binds only to a `ParamKind::Keyword` slot. False
    /// for shapes whose optional keywords ingest may have lowered to
    /// positionals-with-default, which a key must still find by name.
    keywords_by_kind: bool,
}

/// A parameter's type from what the call sites passed AND what its
/// default is: an optional parameter no caller passes IS its default,
/// and one some callers pass is the union. `None` when neither says
/// anything (an observation of `Var` is no observation — see
/// `place_keyword_args`).
/// The type of a captured block parameter (`def switch_locale(&action)`):
/// a callable whose arguments and answer are unknown here. `action.call`
/// answers `untyped`, and passing it on (`I18n.with_locale(locale,
/// &action)`) is a read of a bound local rather than of nothing.
fn captured_block_ty() -> Ty {
    Ty::Fn(Box::new(FnTy {
        params: vec![].into(),
        block: None,
        ret: std::sync::Arc::new(Ty::Untyped),
        effects: crate::effect::EffectSet::default(),
    }))
}

/// What a parameter is typed as inside its method, given what its
/// signature declares and what the call sites were seen to pass.
///
/// A declaration that is fully spelled out IS the parameter's type: the
/// method body is written against it, and a call site that disagrees
/// (a `nil` the analysis inferred because the only value it saw assigned
/// was `nil`, an empty `[]` literal) is a fact about the caller, not
/// about the parameter. Before this, the observation won whenever there
/// was one, so `#: (FatalError error) -> void` above a helper that one
/// caller passed a nil-typed attribute to typed `error` as `nil`, and
/// `error.message` failed to dispatch on it.
///
/// A declaration that leaves something `untyped` (`Hash[Symbol,
/// untyped]`, a bare `Array`) is a hint the observation may sharpen, so
/// there the observation still wins when it is something, and the
/// declaration fills in where the call sites said nothing.
fn prefer_declared(declared: Option<Ty>, observed: Option<Ty>) -> Option<Ty> {
    match (declared, observed) {
        (Some(d), _) if !d.mentions_unknown() => Some(d),
        (_, Some(o)) if !matches!(o, Ty::Var { .. }) => Some(o),
        (d, o) => d.or(o),
    }
}

/// What the calls by one method name in the app's tests pass: the
/// fewest positional arguments, and the keywords every one of them
/// names. By name alone: a call whose receiver is another class only
/// keeps a default that could have been dropped.
#[derive(Debug)]
struct TestCalls {
    positional: usize,
    keywords: crate::det::HashSet<Symbol>,
}

impl TestCalls {
    /// Whether some call may leave slot `i` (named `keyword`, if a call
    /// fills it by name) to its default.
    fn leave(&self, i: usize, keyword: Option<&Symbol>) -> bool {
        match keyword {
            Some(name) => !self.keywords.contains(name),
            None => i >= self.positional,
        }
    }
}

/// The name a call fills `param` by, if it is a keyword, or one ingest
/// flattened into a positional (`Param::from_keyword`).
fn param_keyword(param: &crate::dialect::Param) -> Option<&Symbol> {
    (param.keyword || param.from_keyword).then_some(&param.name)
}

/// [`TestCalls`] per method name, from every test body. A splat, `...`,
/// `**`, or the name written as a symbol (`send(:add, …)`,
/// `method(:add)`) counts as passing no positional argument and naming
/// no keyword.
fn test_call_arities(app: &App) -> HashMap<Symbol, TestCalls> {
    fn note(out: &mut HashMap<Symbol, TestCalls>, name: &Symbol, positional: usize, keywords: crate::det::HashSet<Symbol>) {
        match out.get_mut(name) {
            Some(calls) => {
                calls.positional = calls.positional.min(positional);
                calls.keywords.retain(|k| keywords.contains(k));
            }
            None => {
                out.insert(name.clone(), TestCalls { positional, keywords });
            }
        }
    }
    fn walk(e: &Expr, out: &mut HashMap<Symbol, TestCalls>) {
        match &*e.node {
            ExprNode::Send { recv, method, args, block, .. } => {
                let opaque = args.iter().any(|a| matches!(&*a.node,
                    ExprNode::Splat { .. } | ExprNode::ForwardArgs | ExprNode::ForwardKeywords
                        | ExprNode::ForwardKeywordsWithPairs { .. } | ExprNode::KeywordSplat { .. }));
                let mut positional = 0;
                let mut keywords = crate::det::HashSet::default();
                let mut named = true;
                for arg in args {
                    match &*arg.node {
                        ExprNode::Hash { entries, kwargs: true } => {
                            for (key, value) in entries {
                                match &*key.node {
                                    // The keyword, not a mention of a method.
                                    ExprNode::Lit { value: Literal::Sym { value: k } } => {
                                        keywords.insert(k.clone());
                                    }
                                    // A computed key is an expression like any
                                    // other: `keyed(record.add => 1)` calls `add`.
                                    _ => {
                                        named = false;
                                        walk(key, out);
                                    }
                                }
                                walk(value, out);
                            }
                        }
                        ExprNode::KeywordSplat { .. } | ExprNode::ForwardKeywords | ExprNode::ForwardKeywordsWithPairs { .. } => walk(arg, out),
                        _ => {
                            positional += 1;
                            walk(arg, out);
                        }
                    }
                }
                if opaque || !named {
                    positional = if opaque { 0 } else { positional };
                    keywords.clear();
                }
                note(out, method, positional, keywords);
                if let Some(recv) = recv {
                    walk(recv, out);
                }
                if let Some(block) = block {
                    walk(block, out);
                }
                return;
            }
            ExprNode::Lit { value: Literal::Sym { value } } | ExprNode::MethodRef { name: value, .. } => {
                note(out, value, 0, Default::default());
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = HashMap::default();
    for module in &app.test_modules {
        let methods = module.helpers.iter().chain(module.inner_classes.iter().flat_map(|c| c.methods()));
        let bodies = module.setup.iter()
            .chain(module.tests.iter().map(|t| &t.body))
            .chain(methods.flat_map(|m| m.params.iter().filter_map(|p| p.default.as_ref()).chain(std::iter::once(&m.body))));
        for body in bodies {
            walk(body, &mut out);
        }
    }
    out
}

fn param_ty_with_default(observed: Option<Ty>, default: Option<&Expr>, defaulted: bool) -> Option<Ty> {
    let observed = observed.filter(|t| !matches!(t, Ty::Var { .. }));
    if let Some(o) = observed.as_ref().filter(|_| !defaulted) {
        return Some(o.clone());
    }
    let default = default
        .and_then(|d| d.ty.clone().map(|t| class_object_arg_ty(d, t)))
        .filter(|t| !matches!(t, Ty::Var { .. }));
    match (observed, default) {
        (Some(o), Some(d)) => Some(crate::analyze::body::union_of(o, d)),
        (Some(o), None) => Some(o),
        // A `nil` default says the parameter is nilable, not that it is
        // always nil: with no call-site evidence the value is unknown.
        (None, Some(Ty::Nil)) => None,
        (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

/// Modules whose methods `type_production_bodies` reads for one controller.
///
/// The controller's own `include` and `prepend` arguments, then each
/// module's includes. Parent controllers are not walked: a parent's
/// modules are visited when that parent is typed. Order is the order
/// the typing pass consults, so the first definition of a name wins.
fn controller_mixed_in_modules(
    controller: &Controller,
    module_includes: &HashMap<ClassId, Vec<ClassId>>,
) -> Vec<ClassId> {
    let mut mixed_in = controller_includes(controller);
    let mut seen: BTreeSet<ClassId> = mixed_in.iter().cloned().collect();
    let mut qi = 0;
    while qi < mixed_in.len() {
        let module = mixed_in[qi].clone();
        qi += 1;
        if let Some(nested) = module_includes.get(&module) {
            for include in nested {
                if seen.insert(include.clone()) {
                    mixed_in.push(include.clone());
                }
            }
        }
    }
    mixed_in
}

/// Owned method bodies for [`controller_mixed_in_modules`] across every
/// controller. A later reopening of one module name wins, matching the
/// includes map. The clone is the pre-typing snapshot: typing writes
/// the live `library_classes` methods while this map stays in use
/// across fixpoint rounds, so the entries cannot be borrows.
fn controller_concern_method_snapshot(
    app: &App,
    module_includes: &HashMap<ClassId, Vec<ClassId>>,
) -> HashMap<ClassId, Vec<MethodDef>> {
    let mut wanted: BTreeSet<ClassId> = BTreeSet::new();
    for controller in &app.controllers {
        wanted.extend(controller_mixed_in_modules(controller, module_includes));
    }
    app.library_classes
        .iter()
        .filter(|lc| lc.is_module && wanted.contains(&lc.name))
        .map(|lc| (lc.name.clone(), lc.methods().cloned().collect::<Vec<_>>()))
        .collect()
}

pub(crate) fn controller_includes(controller: &Controller) -> Vec<ClassId> {
    controller_include_groups(controller).into_iter().flatten().collect()
}

/// The controller's `include` (and `prepend`) statements, one inner
/// list per statement in source order, each in the order its arguments
/// were written. The grouping is what the filter-registration order
/// needs: Ruby processes one statement's arguments last-first, but
/// statements first-to-last.
///
/// `prepend Mod` is folded in here too — same membership (a
/// prepended module's directly-defined instance methods, and any
/// concern filters it exports, become reachable exactly like an
/// included module's), but NOT the same priority: Ruby puts a
/// prepended module AHEAD of the class in the method-resolution
/// order, so it should win a name collision with the class's own
/// method, and this walk doesn't distinguish that — a prepended
/// module that redefines a name the controller also defines itself
/// resolves to the controller's own version here, the wrong one. See
/// `CONSUMED_CONTROLLER_MACROS`'s `"prepend"` entry for why that's an
/// accepted gap rather than a blocker: no controller in this
/// codebase's fixtures collides that way.
pub(crate) fn controller_include_groups(controller: &Controller) -> Vec<Vec<ClassId>> {
    controller_include_statements(controller).into_iter().map(|(_, group)| group).collect()
}

/// [`controller_include_groups`], each statement with its index in
/// `controller.body`: where its concerns' `included` blocks run.
pub(crate) fn controller_include_statements(controller: &Controller) -> Vec<(usize, Vec<ClassId>)> {
    let mut out = Vec::new();
    for (index, item) in controller.body.iter().enumerate() {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if !matches!(method.as_str(), "include" | "prepend") {
            continue;
        }
        let mut group = Vec::new();
        for arg in args {
            if let ExprNode::Const { path } = &*arg.node {
                group.push(mixin_path_id(path));
            }
        }
        if !group.is_empty() {
            out.push((index, group));
        }
    }
    out
}

fn record_const(expr: &Expr, out: &mut HashMap<Symbol, Ty>) {
    let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node else {
        return;
    };
    let Some(last) = path.last() else { return };
    if let Some(ty) = value.ty.clone() {
        out.insert(last.clone(), ty);
    }
}

/// Remove the `Nil` arm from a union. A bare `Nil` (or a union that
/// was nothing but `Nil`) is preserved — there's no non-nil shape to
/// fall back to. Used when building the controller-wide ivar base,
/// where the find-then-guard idiom makes nilable ivars effectively
/// non-nil on the path that reaches a cross-method reader.
/// A method's return type is the union of every `return X` value type
/// reachable in its body PLUS the tail (implicit-return) expression's
/// type. The body-typer types a `return` *expression* as `Bottom` — it
/// diverges at that source position — so a method whose tail diverges
/// (every path `return`s, or the tail is a `case`/`begin` whose arms
/// all return) reports `body.ty == Bottom` even though the early
/// `return`s carry the real type. Reading only `body.ty` then harvests
/// `Bottom`, and a caller's `result[:k]` fails dispatch on `Bottom`.
/// Collect the returns and union them with the non-`Bottom` tail.
/// `name=` — an attribute writer, as distinct from the comparison
/// operators that also end in `=`.
pub(crate) fn is_setter_name(name: &Symbol) -> bool {
    let n = name.as_str();
    n.ends_with('=')
        && !matches!(n, "==" | "!=" | "<=" | ">=" | "===" | "[]=")
        && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
}

/// A body that is nothing but `raise NotImplementedError` — the abstract
/// hook a concern or base class declares for its includer or subclass
/// to implement (`def set_class; raise NotImplementedError, "..."; end`).
fn is_abstract_body(body: &Expr) -> bool {
    match &*body.node {
        ExprNode::Seq { exprs } => exprs.len() == 1 && is_abstract_body(&exprs[0]),
        ExprNode::Send { recv: None, method, args, .. } if matches!(method.as_str(), "raise" | "fail") => {
            let names_it = |e: &Expr| match &*e.node {
                ExprNode::Const { path } => path.last().is_some_and(|s| s.as_str() == "NotImplementedError"),
                ExprNode::Send { recv: Some(r), method, .. } if method.as_str() == "new" => {
                    matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "NotImplementedError"))
                }
                _ => false,
            };
            args.first().is_some_and(names_it)
        }
        _ => false,
    }
}

/// `App::helper_method_index` without the names whose module defines them
/// only as `def self.x`: ingest indexes every method of a helper module, and a
/// helper body's bare call reaches the view's instance methods, never a
/// module's singleton one. The index keeps one owner per name, so a module
/// whose `def self.x` took the entry hands it back to the helper that
/// defines `x` on the instance side — the last in `helper :all`'s sorted
/// order, as the view's own lookup would find it.
fn helper_instance_index(app: &App) -> HashMap<Symbol, ClassId> {
    // The library classes by name, once, instead of a scan of every
    // library class per helper name.
    let mut by_name: std::collections::HashMap<&ClassId, Vec<&crate::dialect::LibraryClass>> = std::collections::HashMap::new();
    for lc in &app.library_classes {
        by_name.entry(&lc.name).or_default().push(lc);
    }
    let defines = |owner: &ClassId, name: &Symbol| {
        by_name.get(owner).is_some_and(|lcs| {
            lcs.iter().any(|lc| lc.methods().any(|m| &m.name == name && m.receiver == crate::dialect::MethodReceiver::Instance))
        })
    };
    // Every helper module, not only the index's owners: a module whose
    // every name a later one took owns no entry at all.
    let owners: std::collections::BTreeSet<&ClassId> =
        app.helper_method_index.values().chain(app.helper_modules.iter()).collect();
    app.helper_method_index
        .iter()
        .filter_map(|(name, owner)| {
            let owner = if defines(owner, name) { owner } else { *owners.iter().rev().find(|o| defines(o, name))? };
            Some((name.clone(), owner.clone()))
        })
        .collect()
}

fn effective_return_ty(body: &Expr) -> Option<Ty> {
    effective_return_ty_with(body, |value| value.ty.clone())
}

fn effective_return_ty_with(body: &Expr, value_ty: fn(&Expr) -> Option<Ty>) -> Option<Ty> {
    let mut tys: Vec<Ty> = Vec::new();
    let mut saw_return = false;
    collect_return_types(body, &mut tys, &mut saw_return, value_ty);
    // Not the known arms alone: parslet's `Atoms::Base#apply` returns an
    // unknown `result` beside `context.err_at(...)`, and harvesting only
    // the latter typed every parse result as a `Parslet::Cause`.
    if returns_an_unknown(body) {
        return Some(crate::analyze::body::unknown());
    }
    // Tail (implicit return). Drop `Bottom` so an all-diverging tail
    // doesn't poison the union; keep everything else.
    if let Some(t) = value_ty(body) {
        if !matches!(t, Ty::Bottom) {
            tys.push(t.clone());
        }
    }
    if tys.is_empty() {
        // A method that reaches a `return` does not diverge, whatever
        // the returned value's shape. Harvesting `Bottom` here is not
        // a gap but a LIE, and dispatch acts on it: campfire's
        // `Fetch#fetch_content_type` is `request(url, Head, ip:) { |r|
        // return r["Content-Type"] }` over an untyped `r`, so every
        // collected type was open and the tail (`raise`) was `Bottom`
        // — the caller's `…&.downcase` then saw a receiver typed
        // exactly `Nil` and failed dispatch. Answer `unknown` instead,
        // which is what "it returns something we can't name" means.
        if saw_return && matches!(body.ty, Some(Ty::Bottom)) {
            return Some(crate::analyze::body::unknown());
        }
        // An abstract hook returns whatever its implementation does, not
        // `Bottom`: harvesting that made every call on the result (`set_class.new`)
        // a dispatch failure on an unreachable type.
        if !saw_return && is_abstract_body(body) {
            return Some(Ty::Untyped);
        }
        // Nothing usable collected — preserve prior behavior so the
        // `Var`/`Bottom`/`None` fallbacks downstream are unchanged.
        return body.ty.clone();
    }
    Some(crate::analyze::body::union_many(tys))
}

fn returns_an_unknown(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Return { value } => value.ty.as_ref().is_some_and(Ty::has_unknown_arm) || returns_an_unknown(value),
        ExprNode::Lambda { .. } => false,
        ExprNode::Send { recv, args, block, method, .. } => {
            recv.as_ref().is_some_and(returns_an_unknown)
                || args.iter().any(returns_an_unknown)
                || (!matches!(method.as_str(), "lambda" | "define_method")
                    && block.as_ref().is_some_and(|b| matches!(&*b.node, ExprNode::Lambda { body, .. } if returns_an_unknown(body))))
        }
        ExprNode::Apply { fun, args, block } => {
            returns_an_unknown(fun)
                || args.iter().any(returns_an_unknown)
                || block.as_ref().is_some_and(|b| matches!(&*b.node, ExprNode::Lambda { body, .. } if returns_an_unknown(body)))
        }
        _ => {
            let mut found = false;
            expr.node.for_each_child(&mut |c| found |= returns_an_unknown(c));
            found
        }
    }
}

/// Collect the value type of every `return X` reachable from `expr`
/// without crossing a closure boundary. `Bottom`/`Var` values are
/// skipped (no usable shape).
///
/// A block attached to a call is NOT such a boundary. `return` inside
/// `do…end` / `{ }` exits the enclosing METHOD, and that is how a
/// value escapes a yielding helper: campfire's
/// `Opengraph::Fetch#fetch_document` is `request(url, Get, ip:) { |r|
/// return body_if_acceptable(r) }`, and `request` itself ends in
/// `raise TooManyRedirectsError`. Reading only the call's own type
/// harvested `Bottom`, so `location.read_html.force_encoding` and
/// `…fetch_content_type&.downcase` both failed dispatch on `Nil`.
///
/// The boundary is a `Lambda` in VALUE position (`scope :x, -> { … }`,
/// an argument, an assignment) — a stabby lambda's `return` returns
/// from the lambda. Blocks and lambdas share one IR node, so the
/// distinction is structural: a `Lambda` reached as a call's `block`
/// is a block; a `Lambda` reached any other way is a closure. Two
/// receivers make a `{ }` block a closure anyway and are named:
/// `lambda` (a lambda's `return` is lambda-local) and `define_method`
/// (the `return` belongs to the method being defined).
fn collect_return_types(expr: &Expr, out: &mut Vec<Ty>, saw: &mut bool, value_ty: fn(&Expr) -> Option<Ty>) {
    match &*expr.node {
        ExprNode::Return { value } => {
            *saw = true;
            if let Some(t) = value_ty(value) {
                if !t.is_open() {
                    out.push(t.clone());
                }
            }
            collect_return_types(value, out, saw, value_ty);
        }
        // A `Lambda` reached here is in value position — a closure
        // boundary. The `Send`/`Apply` arms below step past the node
        // for the block case, so this arm never sees a block.
        ExprNode::Lambda { .. } => {}

        ExprNode::Send { recv, args, block, method, .. } => {
            if let Some(r) = recv {
                collect_return_types(r, out, saw, value_ty);
            }
            for a in args {
                collect_return_types(a, out, saw, value_ty);
            }
            // `lambda { return }` is lambda-local, and
            // `define_method(:x) { return }` belongs to the method
            // being defined. Every other block's `return` is ours.
            if !matches!(method.as_str(), "lambda" | "define_method") {
                if let Some(b) = block {
                    collect_block_return_types(b, out, saw, value_ty);
                }
            }
        }
        ExprNode::Apply { fun, args, block } => {
            collect_return_types(fun, out, saw, value_ty);
            for a in args {
                collect_return_types(a, out, saw, value_ty);
            }
            if let Some(b) = block {
                collect_block_return_types(b, out, saw, value_ty);
            }
        }

        _ => expr.node.for_each_child(&mut |c| collect_return_types(c, out, saw, value_ty)),
    }
}

/// Walk a call's block body for `return`s that belong to the enclosing
/// method. Steps past the `Lambda` node deliberately: reaching the body
/// through `collect_return_types` would hit the closure-boundary arm.
fn collect_block_return_types(block: &Expr, out: &mut Vec<Ty>, saw: &mut bool, value_ty: fn(&Expr) -> Option<Ty>) {
    match &*block.node {
        ExprNode::Lambda { body, .. } => collect_return_types(body, out, saw, value_ty),
        // A block passed as `&blk` (or any non-literal block operand)
        // has no body here.
        _ => {}
    }
}

/// Ivars a FRAMEWORK method assigns, which no `@x = …` in the action
/// body can show.
///
/// `extract_ivar_assignments` reads syntax, and the syntax is honest
/// about everything the app writes. It cannot see a runtime method that
/// assigns on the controller's behalf: geared_pagination's
/// `set_page_and_extract_portion_from` sets `@page` inside
/// `runtime/ruby/action_controller/pagination.rb`, the gem exposes no
/// `page` reader, and the VIEW is the only consumer — so every template
/// reading `@page.records` / `@page.last?` / `@page.next_param` reported
/// `@page has no known type`. Six of campfire's, across four templates.
///
/// One entry, deliberately: this is a table of framework methods whose
/// whole purpose is the assignment, not a general effect analysis. A
/// method that merely *might* touch an ivar does not belong here — the
/// binding it writes is trusted downstream.
fn bind_framework_assigned_ivars(body: &Expr, ivars: &mut HashMap<Symbol, Ty>) {
    fn walk(e: &Expr, out: &mut HashMap<Symbol, Ty>) {
        if let ExprNode::Send { method, .. } = &*e.node {
            if method.as_str() == "set_page_and_extract_portion_from" {
                out.entry(Symbol::from("page")).or_insert_with(|| Ty::Class {
                    id: ClassId(Symbol::from("ActionController::Page")),
                    args: vec![].into(),
                });
            }
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    walk(body, ivars);
}

fn resolve_bare_indifferent_ty(ty: &Ty, scope: &str, classes: &HashMap<ClassId, ClassInfo>) -> Ty {
    match ty {
        Ty::Class { id, args } => {
            let new_args: Vec<Ty> = args.iter().map(|t| resolve_bare_indifferent_ty(t, scope, classes)).collect();
            if let Some(prefix) = scope.rsplit_once("::").map(|(p, _)| p)
                && id.0.as_str().strip_suffix("::HashWithIndifferentAccess") == Some(prefix)
                && new_args.len() <= 2
            {
                let bare = ClassId(Symbol::from("HashWithIndifferentAccess"));
                if let Some(outer) = body::lexical_class(&bare, scope, classes) {
                    return Ty::Class { id: outer, args: new_args.into() };
                }
                return match new_args.as_slice() {
                    [] => indifferent::of(Ty::Untyped),
                    [value] | [_, value] => indifferent::of(value.clone()),
                    _ => unreachable!(),
                };
            }
            Ty::Class { id: id.clone(), args: new_args.into() }
        }
        Ty::Array { elem } => Ty::Array {
            elem: std::sync::Arc::new(resolve_bare_indifferent_ty(elem, scope, classes)),
        },
        Ty::Hash { key, value } => Ty::Hash {
            key: std::sync::Arc::new(resolve_bare_indifferent_ty(key, scope, classes)),
            value: std::sync::Arc::new(resolve_bare_indifferent_ty(value, scope, classes)),
        },
        Ty::Tuple { elems } => Ty::Tuple {
            elems: elems.iter().map(|t| resolve_bare_indifferent_ty(t, scope, classes)).collect(),
        },
        Ty::Union { variants } => Ty::Union {
            variants: variants.iter().map(|t| resolve_bare_indifferent_ty(t, scope, classes)).collect(),
        },
        Ty::Fn(fn_ty) => {
            let FnTy { params, block, ret, effects } = &**fn_ty;
            Ty::Fn(Box::new(FnTy {
                params: params
                    .iter()
                    .map(|p| crate::ty::Param {
                        name: p.name.clone(),
                        ty: resolve_bare_indifferent_ty(&p.ty, scope, classes).into(),
                        kind: p.kind.clone(),
                    })
                    .collect(),
                block: block.as_ref().map(|b| std::sync::Arc::new(resolve_bare_indifferent_ty(b, scope, classes))),
                ret: std::sync::Arc::new(resolve_bare_indifferent_ty(ret, scope, classes)),
                effects: effects.clone(),
            }))
        }
        other => other.clone(),
    }
}

fn resolve_rbs_declared_ty(ty: &Ty, scope: &str, classes: &HashMap<ClassId, ClassInfo>) -> Ty {
    match ty {
        Ty::Class { id, args } => {
            let new_args: Vec<Ty> = args.iter().map(|t| resolve_rbs_declared_ty(t, scope, classes)).collect();
            if let Some(resolved) = body::lexical_class(id, scope, classes) {
                return Ty::Class { id: resolved, args: new_args.into() };
            }
            // In nested scope `Reports::Reader`, a bare `HashWithIndifferentAccess`
            // was scope-prefixed by `rbs.rs` to `Reports::HashWithIndifferentAccess`.
            // When no enclosing scope defines a class of that name, map it to the
            // top-level ActiveSupport::HashWithIndifferentAccess type.
            if let Some(prefix) = scope.rsplit_once("::").map(|(p, _)| p)
                && id.0.as_str().strip_suffix("::HashWithIndifferentAccess") == Some(prefix)
                && new_args.len() <= 2
            {
                let bare = ClassId(Symbol::from("HashWithIndifferentAccess"));
                if let Some(outer) = body::lexical_class(&bare, scope, classes) {
                    return Ty::Class { id: outer, args: new_args.into() };
                }
                return match new_args.as_slice() {
                    [] => indifferent::of(Ty::Untyped),
                    [value] | [_, value] => indifferent::of(value.clone()),
                    _ => unreachable!(),
                };
            }
            Ty::Class { id: id.clone(), args: new_args.into() }
        }
        Ty::Array { elem } => Ty::Array {
            elem: std::sync::Arc::new(resolve_rbs_declared_ty(elem, scope, classes)),
        },
        Ty::Hash { key, value } => Ty::Hash {
            key: std::sync::Arc::new(resolve_rbs_declared_ty(key, scope, classes)),
            value: std::sync::Arc::new(resolve_rbs_declared_ty(value, scope, classes)),
        },
        Ty::Tuple { elems } => Ty::Tuple {
            elems: elems.iter().map(|t| resolve_rbs_declared_ty(t, scope, classes)).collect(),
        },
        Ty::Union { variants } => Ty::Union {
            variants: variants.iter().map(|t| resolve_rbs_declared_ty(t, scope, classes)).collect(),
        },
        Ty::Fn(fn_ty) => {
            let FnTy { params, block, ret, effects } = &**fn_ty;
            Ty::Fn(Box::new(FnTy {
                params: params
                    .iter()
                    .map(|p| crate::ty::Param {
                        name: p.name.clone(),
                        ty: resolve_rbs_declared_ty(&p.ty, scope, classes).into(),
                        kind: p.kind.clone(),
                    })
                    .collect(),
                block: block.as_ref().map(|b| std::sync::Arc::new(resolve_rbs_declared_ty(b, scope, classes))),
                ret: std::sync::Arc::new(resolve_rbs_declared_ty(ret, scope, classes)),
                effects: effects.clone(),
            }))
        }
        other => other.clone(),
    }
}

/// The one of `targets` a constant receiver names: the class it was typed
/// as, or its path as written, `::Current` the same as `Current`.
fn named_target(recv: &crate::expr::Expr, targets: &crate::det::HashSet<&ClassId>) -> Option<ClassId> {
    let ExprNode::Const { path } = &*recv.node else { return None };
    if let Some(Ty::Class { id, .. }) = &recv.ty
        && targets.contains(id)
    {
        return Some(id.clone());
    }
    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    let candidate = ClassId(Symbol::from(written.as_str()));
    targets.contains(&candidate).then_some(candidate)
}

/// Each `<Const>.<name> = <value>` where `<Const>` is one of `targets`,
/// in tree order: the class, the attribute and the value's type. A
/// write whose value carries no shape is left out, so one untyped
/// setter call cannot erase what another site established; the caller
/// unions the rest across write sites.
fn collect_const_attr_writes(
    expr: &crate::expr::Expr,
    targets: &crate::det::HashSet<&ClassId>,
    custom_set: &crate::det::HashSet<&ClassId>,
    out: &mut Vec<(ClassId, Symbol, Ty)>,
) {
    // `Current.user = bot` arrives as a SEND of `user=`, not as an
    // `Assign` — prism spells a receiver-ful attribute write as a call,
    // and only the compound forms (`||=`) become `LValue::Attr`.
    // Also harvest `Current.set(user: bot) { ... }` literal keyword pairs
    // so attributes assigned only through scoped `set` still seed their types,
    // skipping any class with a hand-written `def self.set`.
    if let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*expr.node {
        if let Some(target) = named_target(recv, targets) {
            if block.is_none()
                && let (Some(attr), [value]) = (method.as_str().strip_suffix('='), args.as_slice())
            {
                if let Some(ty) = value.ty.as_ref().filter(|t| !t.is_open()) {
                    out.push((target, Symbol::from(attr), ty.clone()));
                }
            } else if method.as_str() == "set"
                && !custom_set.contains(&target)
                && block.as_ref().is_some_and(|b| matches!(&*b.node, ExprNode::Lambda { .. }))
                && let [opts] = args.as_slice()
                && let ExprNode::Hash { entries, .. } = &*opts.node
            {
                for (k, v) in entries {
                    let attr = match &*k.node {
                        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str()),
                        ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.as_str()),
                        _ => None,
                    };
                    if let (Some(attr), Some(ty)) = (attr, Analyzer::class_object_expr_ty(v).filter(|t| !t.is_open())) {
                        out.push((target.clone(), Symbol::from(attr), ty));
                    }
                }
            }
        }
    }
    // `||=` and `&&=` write what is on their right, or leave the attribute as it was.
    if let ExprNode::OpAssign {
        target: LValue::Attr { recv, name },
        op: crate::expr::OpAssignOp::OrOr | crate::expr::OpAssignOp::AndAnd,
        value,
    } = &*expr.node
        && let Some(target) = named_target(recv, targets)
        && let Some(ty) = value.ty.as_ref().filter(|t| !t.is_open())
    {
        out.push((target, name.clone(), ty.clone()));
    }
    expr.node.for_each_child(&mut |c| collect_const_attr_writes(c, targets, custom_set, out));
}

/// What each body contributed, the last time it was read, to the two
/// whole-app surveys a production pass makes. A body is read again only
/// when a pass has rewritten it since (its class is in `stale`, or
/// `stale` is `None`), or when the set of bodies or of surveyed classes
/// changed; the rest give what they gave then, and the results are
/// replayed in tree order, so they are what a full walk would give.
#[derive(Default)]
struct BodySurveys {
    /// Per hook body (`lower::for_each_owned_hook_body_ref` order): its
    /// writes to a `CurrentAttributes` class's attributes.
    attr_writes: Vec<Vec<(ClassId, Symbol, Ty)>>,
    attr_targets: Vec<ClassId>,
    /// Per model method, controller action and library method body: its
    /// mailer `.with(…)` calls, each a `None` (the call) followed by its
    /// typed literal-symbol keyword pairs.
    mailer_withs: Vec<Vec<(ClassId, Option<(Symbol, Ty)>)>>,
    mailers: Vec<ClassId>,
    /// Per library class: what the library setup reads from its trees
    /// alone, and the classes they were read for, in order.
    library: Vec<LibraryReads>,
    library_names: Vec<ClassId>,
}

/// What the library setup reads from one library class.
#[derive(Clone, Default, PartialEq, Debug)]
struct LibraryReads {
    /// `mailer_templates::spells_template_opts`: whether a method passes
    /// `mail` a `template_name:` or `template_path:`.
    template_opts: bool,
    /// A module's instance-method ivar writes, read onto an empty map
    /// (`None`: not a module).
    ivars: Option<HashMap<Symbol, Ty>>,
}

impl LibraryReads {
    fn of(lc: &crate::dialect::LibraryClass) -> Self {
        LibraryReads {
            template_opts: crate::lower::mailer_templates::spells_template_opts(lc),
            ivars: lc.is_module.then(|| module_ivar_writes(lc, HashMap::default())),
        }
    }
}

/// One module declaration's instance-method ivar writes, onto `found`.
fn module_ivar_writes(c: &crate::dialect::LibraryClass, mut found: HashMap<Symbol, Ty>) -> HashMap<Symbol, Ty> {
    for m in c.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance) {
        extract_ivar_assignments(&m.body, &mut found);
    }
    found
}

/// What the library setup reads from each module: its instance methods'
/// ivar writes, a reopened module's joined in declaration order, and its
/// includes.
#[cfg(test)]
fn module_ivars(app: &App) -> HashMap<ClassId, (HashMap<Symbol, Ty>, Vec<ClassId>)> {
    let mut out: HashMap<ClassId, (HashMap<Symbol, Ty>, Vec<ClassId>)> = HashMap::default();
    for c in app.library_classes.iter().filter(|c| c.is_module) {
        let (found, includes) = out.entry(c.name.clone()).or_default();
        *found = module_ivar_writes(c, std::mem::take(found));
        includes.extend(c.includes().filter(|i| !includes.contains(i)).cloned().collect::<Vec<_>>());
    }
    out
}

impl BodySurveys {
    /// Reads each library class a pass has rewritten since the last read
    /// ([`LibraryReads`]); the rest keep what they gave then.
    fn library_reads(&mut self, app: &App, stale: Option<&crate::det::HashSet<ClassId>>) {
        let reuse = stale.is_some()
            && self.library_names.len() == app.library_classes.len()
            && self.library_names.iter().zip(&app.library_classes).all(|(name, lc)| *name == lc.name);
        if !reuse {
            self.library = vec![LibraryReads::default(); app.library_classes.len()];
            self.library_names = app.library_classes.iter().map(|lc| lc.name.clone()).collect();
        }
        for (i, lc) in app.library_classes.iter().enumerate() {
            if reuse && !stale.is_some_and(|s| s.contains(&lc.name)) {
                continue;
            }
            self.library[i] = LibraryReads::of(lc);
        }
        #[cfg(debug_assertions)]
        for (i, lc) in app.library_classes.iter().enumerate() {
            assert_eq!(LibraryReads::of(lc), self.library[i], "kept library setup reads of {:?} are stale", lc.name);
        }
    }

    /// The names of the library classes `spells_template_opts` holds for.
    fn template_opts<'a>(&self, app: &'a App) -> BTreeSet<&'a str> {
        app.library_classes
            .iter()
            .zip(&self.library)
            .filter(|(_, reads)| reads.template_opts)
            .map(|(lc, _)| lc.name.0.as_str())
            .collect()
    }

    /// Each module's ivar writes and includes, from the kept reads. A
    /// module declared once takes its kept writes; a reopened one is
    /// walked again, each declaration onto the writes of the ones before,
    /// since a join onto earlier writes is not the join of separate reads.
    fn module_ivars(&self, app: &App) -> HashMap<ClassId, (HashMap<Symbol, Ty>, Vec<ClassId>)> {
        let mut declarations: HashMap<&ClassId, usize> = HashMap::default();
        for c in app.library_classes.iter().filter(|c| c.is_module) {
            *declarations.entry(&c.name).or_default() += 1;
        }
        let mut out: HashMap<ClassId, (HashMap<Symbol, Ty>, Vec<ClassId>)> = HashMap::default();
        for (c, reads) in app.library_classes.iter().zip(&self.library).filter(|(c, _)| c.is_module) {
            let (found, includes) = out.entry(c.name.clone()).or_default();
            match &reads.ivars {
                Some(kept) if declarations[&c.name] == 1 => *found = kept.clone(),
                _ => *found = module_ivar_writes(c, std::mem::take(found)),
            }
            includes.extend(c.includes().filter(|i| !includes.contains(i)).cloned().collect::<Vec<_>>());
        }
        out
    }

    fn attr_writes(
        &mut self,
        app: &App,
        targets: &crate::det::HashSet<&ClassId>,
        custom_set: &crate::det::HashSet<&ClassId>,
        stale: Option<&crate::det::HashSet<ClassId>>,
    ) {
        let mut keys: Vec<ClassId> = targets.iter().map(|id| (*id).clone()).collect();
        keys.sort();
        let mut bodies = 0usize;
        crate::lower::for_each_owned_hook_body_ref(app, &mut |_, _| bodies += 1);
        let reuse = stale.is_some() && self.attr_targets == keys && self.attr_writes.len() == bodies;
        if !reuse {
            self.attr_writes = vec![Vec::new(); bodies];
            self.attr_targets = keys;
        }
        let mut at = 0usize;
        let cache = &mut self.attr_writes;
        crate::lower::for_each_owned_hook_body_ref(app, &mut |owner, body| {
            let i = at;
            at += 1;
            if reuse && owner.is_some_and(|o| !stale.is_some_and(|s| s.contains(o))) {
                return;
            }
            cache[i].clear();
            collect_const_attr_writes(body, targets, custom_set, &mut cache[i]);
        });
        #[cfg(debug_assertions)]
        {
            let mut at = 0usize;
            crate::lower::for_each_owned_hook_body_ref(app, &mut |owner, body| {
                let mut walked = Vec::new();
                collect_const_attr_writes(body, targets, custom_set, &mut walked);
                assert_eq!(walked, self.attr_writes[at], "kept attribute writes of {owner:?} are stale");
                at += 1;
            });
        }
    }

    fn mailer_withs(&mut self, app: &App, mailers: &crate::det::HashSet<ClassId>, stale: Option<&crate::det::HashSet<ClassId>>) {
        let mut keys: Vec<ClassId> = mailers.iter().cloned().collect();
        keys.sort();
        if keys.is_empty() {
            self.mailer_withs.clear();
            self.mailers = keys;
            return;
        }
        let bodies: Vec<(&ClassId, &Expr)> = app
            .models
            .iter()
            .flat_map(|m| m.methods().map(move |method| (&m.name, &method.body)))
            .chain(app.controllers.iter().flat_map(|c| c.actions().map(move |a| (&c.name, &a.body))))
            .chain(app.library_classes.iter().flat_map(|lc| lc.methods().map(move |m| (&lc.name, &m.body))))
            .collect();
        let reuse = stale.is_some() && self.mailers == keys && self.mailer_withs.len() == bodies.len();
        if !reuse {
            self.mailer_withs = vec![Vec::new(); bodies.len()];
            self.mailers = keys;
        }
        for (i, (owner, body)) in bodies.iter().enumerate() {
            if reuse && !stale.is_some_and(|s| s.contains(*owner)) {
                continue;
            }
            self.mailer_withs[i].clear();
            collect_mailer_withs(body, mailers, &mut self.mailer_withs[i]);
        }
        #[cfg(debug_assertions)]
        for (i, (owner, body)) in bodies.iter().enumerate() {
            let mut walked = Vec::new();
            collect_mailer_withs(body, mailers, &mut walked);
            assert_eq!(walked, self.mailer_withs[i], "kept mailer calls of {owner:?} are stale");
        }
    }

    /// Parameterized mailers' params, unioned per key across `.with`
    /// call sites in tree order.
    fn mailer_with_params(&self) -> HashMap<ClassId, crate::ty::Row> {
        let mut out: HashMap<ClassId, crate::ty::Row> = HashMap::default();
        for (id, pair) in self.mailer_withs.iter().flatten() {
            let row = out.entry(id.clone()).or_insert_with(crate::ty::Row::closed);
            let Some((key, ty)) = pair else { continue };
            let merged = match row.fields.get(key) {
                Some(prev) => crate::analyze::body::union_of(prev.clone(), ty.clone()),
                None => ty.clone(),
            };
            row.fields.insert(key.clone(), merged);
        }
        out
    }
}

/// A binding worth carrying to a SUBCLASS: one that is an answer.
///
/// `is_unknown` is not enough. `Account | untyped` is neither `Var` nor
/// `Untyped`, so it passes that test — and then it unions into the
/// subclass's controller-wide environment and widens a sibling binding
/// of the same name that WAS clean. Mastodon's `@account` hovered as
/// `Account` before this persistence existed and as `Account | untyped`
/// after, which is the IDE's whole product getting worse to close a
/// campfire error.
///
/// So: no open or gradual arm anywhere in a top-level union, and not
/// one itself. The persistence exists to carry a shaped answer down an
/// inheritance chain; a half-answer is what the Phase-A harvest already
/// provides, and layering one can only subtract.
fn is_clean_binding(ty: &Ty) -> bool {
    match ty {
        Ty::Union { variants } => variants.iter().all(|v| !v.is_unknown()),
        t => !t.is_unknown(),
    }
}

/// [`extract_ivar_assignments`] over `methods`, where an index write
/// through one of the class's memoizing readers on the method's own side
/// (`_kinds[label] = kind`, `def self._kinds = @kinds ||= {}`) joins the
/// reader's ivar as `@kinds[label] = kind` does. `class_methods` is every
/// method of the class, whose readers are looked up.
pub(crate) fn extract_methods_ivar_assignments<'a>(
    methods: impl IntoIterator<Item = &'a crate::dialect::MethodDef>,
    class_methods: impl IntoIterator<Item = &'a crate::dialect::MethodDef> + Clone,
    out: &mut HashMap<Symbol, Ty>,
    untyped_keys: bool,
) {
    let readers = [crate::dialect::MethodReceiver::Instance, crate::dialect::MethodReceiver::Class]
        .map(|side| hash_readers(class_methods.clone().into_iter(), side));
    for method in methods {
        let env = ivar_set::IvarNameEnv {
            self_class: None,
            owned: None,
            lookup: None,
            models_by_ivar: None,
            hash_readers: Some(&readers[(method.receiver == crate::dialect::MethodReceiver::Class) as usize]),
            untyped_keys,
        };
        extract_ivar_assignments_in(&method.body, out, &env);
    }
}

/// The methods on one side of a class that answer a single ivar and do
/// nothing else, keyed by name: `def _kinds = @kinds ||= {}` (the
/// memoized registry) or `def kinds = @kinds`. `_kinds[k] = v` through
/// one writes `@kinds`'s hash as `@kinds[k] = v` would, so the index-write
/// join in [`extract_ivar_assignments_in`] can count it. A name defined
/// more than once on the side is a reader only when every definition
/// reads the same ivar: any other definition may be the one that runs
/// (a later `def` overrides, and reopened bodies don't fix an order here).
pub(crate) fn hash_readers<'a>(
    methods: impl Iterator<Item = &'a crate::dialect::MethodDef>,
    side: crate::dialect::MethodReceiver,
) -> HashMap<Symbol, Symbol> {
    let mut out: HashMap<Symbol, Symbol> = HashMap::default();
    let mut ambiguous: BTreeSet<Symbol> = BTreeSet::new();
    for m in methods.filter(|m| m.receiver == side) {
        let ivar = (m.params.is_empty() && m.block_param.is_none())
            .then(|| reader_ivar(&m.body))
            .flatten();
        let Some(ivar) = ivar else {
            ambiguous.insert(m.name.clone());
            continue;
        };
        if out.get(&m.name).is_some_and(|prev| *prev != ivar) {
            ambiguous.insert(m.name.clone());
        }
        out.insert(m.name.clone(), ivar);
    }
    for name in ambiguous {
        out.remove(&name);
    }
    out
}

/// The ivar a reader body answers: `@x`, or `@x ||= {}`.
fn reader_ivar(body: &Expr) -> Option<Symbol> {
    let body = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    match &*body.node {
        ExprNode::Ivar { name } => Some(name.clone()),
        ExprNode::OpAssign { target: LValue::Ivar { name }, op: crate::expr::OpAssignOp::OrOr, value }
            if matches!(&*value.node, ExprNode::Hash { entries, .. } if entries.is_empty()) =>
        {
            Some(name.clone())
        }
        _ => None,
    }
}

/// The ivar whose hash an index write's receiver names: `@x` itself, or
/// a receiverless (or `self.`) call of a reader in `env.hash_readers`.
fn index_write_ivar(recv: &Expr, env: &ivar_set::IvarNameEnv<'_>) -> Option<Symbol> {
    match &*recv.node {
        ExprNode::Ivar { name } => Some(name.clone()),
        ExprNode::Send { recv: reader_recv, method, args, block: None, .. }
            if args.is_empty() && reader_recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) =>
        {
            env.hash_readers?.get(method).cloned()
        }
        _ => None,
    }
}

/// The ivars `initialize` assigns as statements of its own, across `methods`.
fn ivars_initialized_by<'a>(
    methods: impl Iterator<Item = &'a crate::dialect::MethodDef>,
) -> crate::det::HashSet<Symbol> {
    methods
        .filter(|m| {
            m.name.as_str() == "initialize"
                && m.receiver == crate::dialect::MethodReceiver::Instance
        })
        .flat_map(|m| ivars_assigned_by_statement(&m.body))
        .collect()
}

/// The ivars a method body assigns as statements of its own -- not inside
/// a branch, loop or block, where the write may never run. After the method
/// returns, each of these is set.
fn ivars_assigned_by_statement(body: &Expr) -> Vec<Symbol> {
    let statements: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    let mut out = Vec::new();
    for stmt in statements {
        match &*stmt.node {
            ExprNode::Assign { target: LValue::Ivar { name }, .. } => out.push(name.clone()),
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Ivar { name } = t {
                        out.push(name.clone());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The instance variables each module's own methods write.
fn instance_variables_of_modules(app: &App) -> HashMap<ClassId, Vec<Symbol>> {
    let mut out: HashMap<ClassId, Vec<Symbol>> = HashMap::default();
    for module in app.library_classes.iter().filter(|c| c.is_module) {
        out.entry(module.name.clone()).or_default().extend(module_ivar_writes(module, HashMap::default()).into_keys());
    }
    out
}

/// Harvest `@ivar = expr` / OpAssign / MultiAssign writes from a typed
/// body, union-merging repeated assignments. Used by the analyzer's
/// two-pass library typing and by the Spinel AR RBS probe.
pub fn extract_ivar_assignments(expr: &Expr, out: &mut HashMap<Symbol, Ty>) {
    extract_ivar_assignments_in(expr, out, &ivar_set::IvarNameEnv::NONE);
}

pub(crate) fn extract_ivar_assignments_in(
    expr: &Expr,
    out: &mut HashMap<Symbol, Ty>,
    env: &ivar_set::IvarNameEnv<'_>,
) {
    let mut walk = IvarWalk::default();
    walk_ivar_assignments(expr, out, env, &mut walk);
    // `[]=` writes join once the walk has seen every assignment, so a
    // write that comes before the `{}` seed (or before the class
    // instance that owns `[]=`) gives the same slot as one after it
    // (#617).
    let mut index_writes: std::collections::BTreeMap<Symbol, (Option<Ty>, Ty)> = std::collections::BTreeMap::new();
    for (name, key, value) in walk.index_writes {
        let key = key.filter(|k| !matches!(k, Ty::Var { .. } | Ty::Bottom) && (env.untyped_keys || !matches!(k, Ty::Untyped)));
        let joined = match index_writes.remove(&name) {
            Some((prev_key, prev)) => (
                // Not dropped for one unknown key: `@h[:runs] = 1; @h[name] = 2` still writes the Symbol `:runs`.
                match (prev_key, key) {
                    (Some(Ty::Untyped), Some(k)) | (Some(k), Some(Ty::Untyped)) => Some(k),
                    (Some(a), Some(b)) => Some(crate::analyze::body::union_of(a, b)),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                },
                crate::analyze::body::union_of(prev, value),
            ),
            None => (key, value),
        };
        index_writes.insert(name, joined);
    }
    for (name, (key, value)) in index_writes {
        widen_hash_ivar_value(out, &name, key, value, env.untyped_keys);
        walk.touched.insert(name);
    }
    // The size bound applies once to each slot the walk wrote, after
    // all of its writes are joined: `bound` doesn't distribute over the
    // join, so bounding after each write made the slot depend on the
    // order of its writes (#617).
    for name in walk.touched {
        if let Some(ty) = out.remove(&name) {
            out.insert(name, fixpoint_bound::bound(ty));
        }
    }
}

/// What a walk of one body collects besides the slots themselves.
#[derive(Default)]
struct IvarWalk {
    /// Ivars the walk assigned, bounded once at the end.
    touched: BTreeSet<Symbol>,
    /// `@ivar[k] = v` key and value types, joined into their slots at the end.
    index_writes: Vec<(Symbol, Option<Ty>, Ty)>,
}

fn walk_ivar_assignments(
    expr: &Expr,
    out: &mut HashMap<Symbol, Ty>,
    env: &ivar_set::IvarNameEnv<'_>,
    walk: &mut IvarWalk,
) {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Ivar { name }, value } => {
            // An empty indifferent hash in a slot is `{}`'s pending value: its `[]=` writes type it (`widen_hash_ivar_value`).
            let empty_indifferent = matches!(&*value.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "new" && args.is_empty() && matches!(&*r.node, ExprNode::Const { path }
                    if matches!(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().as_slice(), ["HashWithIndifferentAccess"] | ["ActiveSupport", "HashWithIndifferentAccess"])));
            // A class object stored is the class (`@responder = Devise::Controllers::Responder`), as a method answering it is.
            let ty = if empty_indifferent { Some(crate::analyze::indifferent::of(crate::analyze::body::unknown())) } else { Analyzer::class_object_expr_ty(value) };
            if let Some(ty) = ty {
                // Union with existing entry so repeated assignments to
                // the same ivar accumulate (rather than the last write
                // winning). Mirrors the simple flow-sensitive join.
                let merged = match out.remove(name) {
                    Some(prev) => crate::analyze::body::join_ivar_slot(prev, ty),
                    None => ty,
                };
                out.insert(name.clone(), merged);
                walk.touched.insert(name.clone());
            }
        }
        // Short-circuit compound assignment to an ivar (`@x ||= y`,
        // `@x &&= y`) — the memoization idiom. Recorded the same way as
        // a plain assignment so a controller's `@story ||= Story.find(..)`
        // still flows its type to before_action seeds and views.
        ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } => {
            if let Some(ty) = value.ty.clone().map(|t| class_object_arg_ty(value, t)) {
                let merged = match out.remove(name) {
                    Some(prev) => crate::analyze::body::join_ivar_slot(prev, ty),
                    None => ty,
                };
                out.insert(name.clone(), merged);
                walk.touched.insert(name.clone());
            }
        }
        // `@a, @b = expr` — destructuring assignment. Each ivar target
        // takes its per-position type from the RHS (Array element /
        // Tuple slot / Untyped escape) so a controller's
        // `@stories, @show_more = paginate(...)` flows `@stories` into
        // the view-ivar seed and the controller-wide ivar union.
        // Without this arm the targets are invisible to every harvest.
        ExprNode::MultiAssign { targets, value } => {
            for (i, target) in targets.iter().enumerate() {
                if let LValue::Ivar { name } = target {
                    if let Some(ty) =
                        crate::analyze::body::multiassign_target_ty(value, i)
                    {
                        let merged = match out.remove(name) {
                            Some(prev) => crate::analyze::body::join_ivar_slot(prev, ty),
                            None => ty,
                        };
                        out.insert(name.clone(), merged);
                        walk.touched.insert(name.clone());
                    }
                }
            }
            walk_ivar_assignments(value, out, env, walk);
        }
        // `@hash[k] ||= v` / `@hash[k] = v` in the OpAssign / Assign
        // Index forms (the `||=` accumulator idiom — `@hat_groups[k] ||=
        // []` — and plain index-assign). Widen the ivar hash's value
        // type from the written element so a cross-method or view read
        // (`@hat_groups[hg].sort_by`) sees `Array`, not `Var`. The plain
        // `[]=` Send form is handled by the arm below.
        ExprNode::Assign { target: LValue::Index { recv, index }, value }
        | ExprNode::OpAssign { target: LValue::Index { recv, index }, value, .. } => {
            if let Some(name) = index_write_ivar(recv, env) {
                if let Some(v_ty) = &value.ty {
                    walk.index_writes.push((name, index.ty.clone(), v_ty.clone()));
                }
            }
            walk_ivar_assignments(recv, out, env, walk);
            walk_ivar_assignments(index, out, env, walk);
            walk_ivar_assignments(value, out, env, walk);
        }
        // `@hash[k] = v` parses as Send to `[]=` with @hash as the
        // receiver. The Hash literal `@hash = {}` only seeds key/value
        // as fresh type variables; the actual stored value-type lives
        // in the `[]=` writes. Widen so downstream reads (`raw =
        // @hash[k]`) get a concrete element type instead of TyVar.
        // Mirrors `crystal::library::collect_ivar_assignments`.
        ExprNode::Send { recv: Some(recv), method, args, block, .. }
            if method.as_str() == "[]=" && args.len() == 2 =>
        {
            if let Some(name) = index_write_ivar(recv, env) {
                if let Some(v_ty) = &args[1].ty {
                    walk.index_writes.push((name, args[0].ty.clone(), v_ty.clone()));
                }
            }
            walk_ivar_assignments(recv, out, env, walk);
            for a in args {
                walk_ivar_assignments(a, out, env, walk);
            }
            if let Some(b) = block {
                walk_ivar_assignments(b, out, env, walk);
            }
        }
        // Walk into other Send forms so nested `[]=` writes (e.g.
        // inside a method-chain receiver or arg expression) still
        // get found. Cheap; the special-case above already handles
        // the widening — this is purely recursive descent.
        //
        // `instance_variable_set` is Kernel, not `@ivar =`, so the
        // Assign arm never sees it. Fold a statically resolvable name
        // here so the controller→view channel harvests the write.
        ExprNode::Send { recv, method, args, block, .. } => {
            ivar_set::harvest_ivar_set(recv, method, args, env, out);
            if let Some(r) = recv {
                walk_ivar_assignments(r, out, env, walk);
            }
            for a in args {
                walk_ivar_assignments(a, out, env, walk);
            }
            if let Some(b) = block {
                walk_ivar_assignments(b, out, env, walk);
            }
        }
        ExprNode::Seq { exprs } => {
            for e in exprs {
                walk_ivar_assignments(e, out, env, walk);
            }
        }
        // The condition is walked too: `if (@message = Model.find(..))`
        // assigns the ivar inside the test, a common `find_*` filter
        // idiom. Without visiting `cond`, that ivar never gets typed.
        ExprNode::If { cond, then_branch, else_branch } => {
            walk_ivar_assignments(cond, out, env, walk);
            walk_ivar_assignments(then_branch, out, env, walk);
            walk_ivar_assignments(else_branch, out, env, walk);
        }
        // `while cond; body; end` — body may contain `@hash[k] = v`
        // (Parameters' initialize loop). Without this arm, ivar
        // value-type widening from `[]=` writes inside loops is
        // invisible. The condition is walked for the same
        // assignment-in-test reason as `If`.
        ExprNode::While { cond, body, .. } => {
            walk_ivar_assignments(cond, out, env, walk);
            walk_ivar_assignments(body, out, env, walk);
        }
        ExprNode::RescueModifier { expr, fallback } => {
            walk_ivar_assignments(expr, out, env, walk);
            walk_ivar_assignments(fallback, out, env, walk);
        }
        ExprNode::Case { arms, .. } => {
            for arm in arms {
                walk_ivar_assignments(&arm.body, out, env, walk);
            }
        }
        // `a && (@x = y)` / `a || (@x = y)` — an ivar assigned inside a
        // boolean chain (the `find_*` guard idiom). Descend both sides
        // so the buried assignment still gets typed. (Compound `@x ||= y`
        // is `OpAssign`, handled by its own arm above — not `BoolOp`.)
        ExprNode::BoolOp { left, right, .. } => {
            walk_ivar_assignments(left, out, env, walk);
            walk_ivar_assignments(right, out, env, walk);
        }
        // Rescue/ensure and lifecycle constructs may also contain
        // assignments; recurse to catch them.
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            walk_ivar_assignments(body, out, env, walk);
            for r in rescues {
                walk_ivar_assignments(&r.body, out, env, walk);
            }
            if let Some(e) = else_branch {
                walk_ivar_assignments(e, out, env, walk);
            }
            if let Some(e) = ensure {
                walk_ivar_assignments(e, out, env, walk);
            }
        }
        ExprNode::Lambda { body, .. } => walk_ivar_assignments(body, out, env, walk),
        ExprNode::Return { value } => walk_ivar_assignments(value, out, env, walk),
        // Any other assignment target (local var, constant, attribute) that
        // wasn't matched by the ivar/index arms above. We record no ivar for
        // the target itself, but the RHS can still assign ivars inside a
        // block — `content = Rails.cache.fetch(k) { @newest = ...;
        // @users_by_parent = ... }` (lobsters' `UsersController#tree`).
        // Without descending here, those ivars are invisible to the
        // controller→view channel and read as `ivar_unresolved` in the view.
        ExprNode::Assign { value, .. } | ExprNode::OpAssign { value, .. } => {
            walk_ivar_assignments(value, out, env, walk);
        }
        // `let x = <expr with block> in body` — same reasoning as the local
        // assignment above; walk both the bound value and the body.
        ExprNode::Let { value, body, .. } => {
            walk_ivar_assignments(value, out, env, walk);
            walk_ivar_assignments(body, out, env, walk);
        }
        _ => {}
    }
}

/// Widen an ivar's Hash value-type with the joined value type of the
/// `[]=` writes one body made to it.
///
/// A slot with a Hash spine, bare or as an arm of a union (`Hash[K, V]
/// | Nil`, a hash that is nil on some path), joins `Hash[K, incoming]`
/// with [`body::join_ivar_slot`], the join the plain assignments use;
/// a pending key collapses to `Str` since `[]=` writes use `key.to_s`
/// strings in the runtime conventions here, unless `untyped_keys`, where it
/// stays pending (`@events[name] = e`, where `name` may be a Symbol). A slot with no value yet
/// (absent, `nil` or a pending `Var`) gains `Hash[Str, incoming]`. A
/// slot holding anything else, such as a class instance (`@hash =
/// Foo.new`), is left alone: that class's own `[]=` runs, and the
/// widening exists to grow empty-Hash-literal types, not to retype
/// class instances.
fn widen_hash_ivar_value(out: &mut HashMap<Symbol, Ty>, name: &Symbol, written_key: Option<Ty>, incoming: Ty, untyped_keys: bool) {
    // Not `Str` whatever the key: `@tags = {}; @tags[:lines] = n` typed `Hash[String, _]` and the emit rewrote `:lines` to `"lines"`.
    // Not `Untyped` under `untyped_keys`: it would hold against the key's type once a later round finds it.
    let fallback = || std::sync::Arc::new(written_key.clone().unwrap_or(if untyped_keys { crate::analyze::body::unknown() } else { Ty::Str }));
    let Some(existing) = out.get(name) else {
        out.insert(name.clone(), Ty::Hash { key: fallback(), value: std::sync::Arc::new(incoming) });
        return;
    };
    let arms: &[Ty] = match existing {
        Ty::Union { variants } => variants,
        other => std::slice::from_ref(other),
    };
    if let [arm] = arms
        && let Some(value) = crate::analyze::indifferent::value_of(arm)
    {
        let value = crate::analyze::body::join_ivar_slot(value.clone(), incoming);
        out.insert(name.clone(), crate::analyze::indifferent::of(value));
        return;
    }
    let key = match arms.iter().find(|v| matches!(v, Ty::Hash { .. })) {
        Some(Ty::Hash { key, .. }) if !matches!(**key, Ty::Var { .. }) => match &written_key {
            Some(w) if !matches!(w, Ty::Untyped) => std::sync::Arc::new(crate::analyze::body::union_of((**key).clone(), w.clone())),
            _ => key.clone(),
        },
        Some(_) => fallback(),
        None if arms.iter().all(|v| matches!(v, Ty::Nil | Ty::Var { .. })) => fallback(),
        None => return,
    };
    let write = Ty::Hash { key, value: std::sync::Arc::new(incoming) };
    let merged = crate::analyze::body::join_ivar_slot(existing.clone(), write);
    out.insert(name.clone(), merged);
}

// Diagnostic emission -----------------------------------------------------

/// Re-exports: the shared diagnostic types live in `crate::diagnostic`
/// so the body-typer can annotate `Expr.diagnostic` without a
/// dependency cycle. External callers (tests, future CLIs) continue
/// to import them from `roundhouse::analyze` as before.
pub use crate::diagnostic::{Diagnostic, DiagnosticKind, Severity};

/// Register `typed_store` accessors (the `activerecord-typedstore` gem) as
/// typed instance methods. A `typed_store :col do |s| s.string :name … end`
/// block declares attributes backed by one serialized column — real methods
/// at runtime, but absent from `db/schema.rb`, so the schema-derived
/// attribute pass never sees them. Each `s.<type> :name` adds a getter
/// (`name`), a setter (`name=`), and for booleans a predicate (`name?`).
/// Purely additive — fires only for models that declare such a block.
/// Register plain `attr_accessor` / `attr_reader` / `attr_writer`
/// declarations in a model body as instance methods. These are virtual
/// attributes (e.g. `attr_accessor :previewing, :vote` on Story) — real
/// methods at runtime but absent from `db/schema.rb` and untyped, so they
/// resolve to `Untyped` (the gradual escape). `attr_reader` registers a
/// getter, `attr_writer` a setter, `attr_accessor` both. Additive:
/// `or_insert` so a schema column, typed_store, or harvested method of the
/// same name keeps its more precise type.
/// Collect the ivar names declared by `attr_accessor` / `attr_reader`
/// / `attr_writer` in a model body. These are virtual attributes
/// (`attr_accessor :edit_user_id`) — real ivars at runtime, absent
/// from the schema, of unknown (gradual) type. Seeding them lets a
/// direct `@edit_user_id` read in a model method resolve as `Untyped`
/// rather than `Var`. (`register_attr_accessors` registers the
/// reader/writer *methods*; this is the ivar-seed companion.)
fn collect_attr_accessor_names(body: &[ModelBodyItem]) -> Vec<Symbol> {
    let mut out = Vec::new();
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv, method, args, .. } = &*expr.node else { continue };
        if recv.is_some() {
            continue;
        }
        if !matches!(method.as_str(), "attr_accessor" | "attr_reader" | "attr_writer") {
            continue;
        }
        for arg in args {
            if let Some(name) = symbol_arg(arg) {
                out.push(name.clone());
            }
        }
    }
    out
}

/// `Mailer.with(k: v, …)` call sites across the app, folded to one
/// [`Row`] per mailer: each key's type is the union over sites of the
/// argument's inferred type (untyped arguments contribute nothing, so
/// a site the current pass has not typed yet is simply absent until
/// the fixpoint re-runs). The receiver must name a mailer class
/// exactly — `Mailer.with` chained onto anything else is not this.
/// Each `Mailer.with(k: v, …)` in `body`, in tree order: a `None` for the
/// call, which makes the mailer's params row, then each typed
/// literal-symbol keyword pair.
fn collect_mailer_withs(
    body: &Expr,
    mailers: &crate::det::HashSet<ClassId>,
    out: &mut Vec<(ClassId, Option<(Symbol, Ty)>)>,
) {
    use crate::expr::Literal;
    let mut visit = |e: &Expr| {
        let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node else { return };
        if method.as_str() != "with" {
            return;
        }
        let ExprNode::Const { path } = &*recv.node else { return };
        let id = ClassId(Symbol::from(
            path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::").as_str(),
        ));
        if !mailers.contains(&id) {
            return;
        }
        out.push((id.clone(), None));
        for arg in args {
            let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
                let Some(ty) = v.ty.clone() else { continue };
                if matches!(ty, Ty::Var { .. }) {
                    continue;
                }
                out.push((id.clone(), Some((key.clone(), ty))));
            }
        }
    };
    walk_expr(body, &mut visit);
}

/// Pre-order walk over an expression tree.
fn walk_expr<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    f(e);
    e.node.for_each_child(&mut |c| walk_expr(c, f));
}

/// Register the methods `has_secure_password` generates. The macro
/// (default attribute `:password`, or a custom one passed as the first
/// symbol) adds a write-only virtual attribute and an authenticator:
///   - `<attr>=` / `<attr>_confirmation=` — writers taking the plaintext
///     (Str); they return the assigned value.
///   - `authenticate` (default) / `authenticate_<attr>` (custom) — checks
///     the plaintext against the digest, returning the record on success
///     or false.
/// `or_insert`, so a real `def` of the same name still wins.
fn register_has_secure_password(
    body: &[ModelBodyItem],
    methods: &mut HashMap<Symbol, Ty>,
    class_methods: &mut HashMap<Symbol, Ty>,
    self_ty: &Ty,
) {
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if method.as_str() != "has_secure_password" {
            continue;
        }
        // First positional symbol is the attribute name (kwargs like
        // `validations: false` are Hash args, skipped by symbol_arg);
        // default is `password`.
        let attr = args
            .iter()
            .find_map(|a| symbol_arg(a))
            .map(|s| s.as_str().to_string())
            .unwrap_or_else(|| "password".to_string());
        methods
            .entry(Symbol::from(format!("{attr}=")))
            .or_insert(Ty::Str);
        methods
            .entry(Symbol::from(format!("{attr}_confirmation=")))
            .or_insert(Ty::Str);
        let auth = if attr == "password" {
            "authenticate".to_string()
        } else {
            format!("authenticate_{attr}")
        };
        let auth_ty = Ty::Union { variants: vec![self_ty.clone(), Ty::Bool].into() };
        methods.entry(Symbol::from(auth)).or_insert(auth_ty.clone());
        // Rails 7.1+: the password-reset token round-trip the
        // authentication generator's PasswordsController and mailer
        // use — `user.password_reset_token` (a signed token, Str), its
        // lifetime, `authenticate_password`, and the class-side finders
        // (`find_by_password_reset_token!` raises, the bang-less form
        // answers nil).
        methods
            .entry(Symbol::from(format!("{attr}_reset_token")))
            .or_insert(Ty::Str);
        methods
            .entry(Symbol::from(format!("{attr}_reset_token_expires_in")))
            .or_insert(Ty::Int);
        methods
            .entry(Symbol::from(format!("authenticate_{attr}")))
            .or_insert(auth_ty);
        methods
            .entry(Symbol::from(format!("{attr}_salt")))
            .or_insert(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
        methods
            .entry(Symbol::from(format!("{attr}_challenge")))
            .or_insert(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
        methods
            .entry(Symbol::from(format!("{attr}_challenge=")))
            .or_insert(Ty::Str);
        class_methods
            .entry(Symbol::from(format!("find_by_{attr}_reset_token")))
            .or_insert(Ty::Union { variants: vec![self_ty.clone(), Ty::Nil].into() });
        class_methods
            .entry(Symbol::from(format!("find_by_{attr}_reset_token!")))
            .or_insert(self_ty.clone());
    }
}

/// Register the methods `generates_token_for :purpose` (Rails 7.1)
/// generates: `record.generate_token_for(:purpose)` answers a signed
/// String, `Model.find_by_token_for(:purpose, token)` the record or
/// nil, and the bang form the record (raising). One claimed
/// declaration is enough — the purpose is an argument, not part of the
/// method name.
fn register_generates_token_for(
    model: &crate::dialect::Model,
    methods: &mut HashMap<Symbol, Ty>,
    class_methods: &mut HashMap<Symbol, Ty>,
    self_ty: &Ty,
) {
    // Only the declarations lower::generates_token_for expands: typing
    // one it leaves unclaimed would quiet `check` over a method nothing
    // defines.
    if crate::lower::generates_token_for::token_for_decls(model).is_empty() {
        return;
    }
    methods.entry(Symbol::from("generate_token_for")).or_insert(Ty::Str);
    class_methods
        .entry(Symbol::from("find_by_token_for"))
        .or_insert(Ty::Union { variants: vec![self_ty.clone(), Ty::Nil].into() });
    class_methods.entry(Symbol::from("find_by_token_for!")).or_insert(self_ty.clone());
}

/// Register the methods `has_rich_text :body` generates, method for
/// method as `lower::rich_text::push_owner_methods` expands them:
/// `rich_text_body` / `build_rich_text_body` (the scoped has_one and
/// its builder) and `body` answer the `ActionText::RichText` record;
/// `body?` a Bool; `body=` takes a String or a Content and answers what
/// it was given. The expansion happens at LOWERING; without this
/// registration a typed read of `message.body` — which the
/// `collection:` render of the message partial now produces — failed
/// dispatch on `Message`, where before the local was untyped and the
/// read a silent gradual escape. `or_insert`, so a real `def` wins.
fn register_has_rich_text(model: &crate::dialect::Model, methods: &mut HashMap<Symbol, Ty>) {
    use crate::lower::rich_text;
    // The synthesized record class itself: its `body` reads back as a
    // Content (`serialize :body, coder: ActionText::Content`) and it
    // delegates the Content surface — `push_record_methods`' list.
    if rich_text::is_record_model(model) {
        let content = Ty::Class { id: rich_text::content_class(), args: vec![].into() };
        methods.insert(Symbol::from("body"), content);
        methods.entry(Symbol::from("body=")).or_insert(Ty::Str);
        // `push_record_methods` defines it: the column as stored.
        methods.entry(Symbol::from("body_before_type_cast")).or_insert(Ty::Str);
        for (name, ret) in [
            ("to_s", Ty::Str),
            ("to_plain_text", Ty::Str),
            ("to_html", Ty::Str),
            ("to_trix_html", Ty::Str),
            ("blank?", Ty::Bool),
            ("empty?", Ty::Bool),
            ("present?", Ty::Bool),
        ] {
            methods.entry(Symbol::from(name)).or_insert(ret);
        }
        return;
    }
    let record = Ty::Class { id: rich_text::record_class(), args: vec![].into() };
    for (_, attr) in rich_text::rich_text_attrs(model) {
        let a = attr.as_str();
        for name in [format!("rich_text_{a}"), format!("build_rich_text_{a}"), a.to_string()] {
            methods.entry(Symbol::from(name)).or_insert(record.clone());
        }
        methods.entry(Symbol::from(format!("{a}?"))).or_insert(Ty::Bool);
        methods.entry(Symbol::from(format!("rich_text_{a}_loaded?"))).or_insert(Ty::Bool);
        methods.entry(Symbol::from(format!("{a}="))).or_insert(Ty::Untyped);
    }
}

/// Register methods `has_markdown :name` generates — mirror of
/// [`register_has_rich_text`] for the plain-text association lowerer.
fn register_plain_text_attr(
    model: &crate::dialect::Model,
    schema: &crate::schema::Schema,
    methods: &mut HashMap<Symbol, Ty>,
) {
    use crate::lower::plain_text_attr;
    if plain_text_attr::is_record_model(model) || !plain_text_attr::record_table_present(schema) {
        return;
    }
    let record = Ty::Class { id: plain_text_attr::record_class(), args: vec![].into() };
    for (_, attr) in plain_text_attr::plain_text_attrs(model) {
        let a = attr.as_str();
        for name in [format!("markdown_{a}"), format!("build_markdown_{a}"), a.to_string()] {
            methods.entry(Symbol::from(name)).or_insert(record.clone());
        }
        methods.entry(Symbol::from(format!("{a}?"))).or_insert(Ty::Bool);
        methods.entry(Symbol::from(format!("{a}="))).or_insert(Ty::Untyped);
    }
}

fn register_attr_accessors(body: &[ModelBodyItem], methods: &mut HashMap<Symbol, Ty>) {
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv, method, args, .. } = &*expr.node else { continue };
        if recv.is_some() {
            continue;
        }
        let (reader, writer) = match method.as_str() {
            "attr_accessor" => (true, true),
            "attr_reader" => (true, false),
            "attr_writer" => (false, true),
            _ => continue,
        };
        for arg in args {
            let Some(name) = symbol_arg(arg) else { continue };
            if reader {
                methods.entry(name.clone()).or_insert(Ty::Untyped);
            }
            if writer {
                let setter = Symbol::from(format!("{}=", name.as_str()));
                methods.entry(setter).or_insert(Ty::Untyped);
            }
        }
    }
}

/// Rails' role and shard switching, the class methods `runtime/spinel/db.rb` answers on ActiveRecord::Base.
const ROUTED_SCOPE_METHODS: &[(&str, Ty)] = &[
    ("connected_to", Ty::Untyped),
    ("while_preventing_writes", Ty::Untyped),
    ("connected_to?", Ty::Bool),
    ("current_preventing_writes", Ty::Bool),
    ("current_role", Ty::Sym),
    ("current_shard", Ty::Sym),
    ("default_shard", Ty::Sym),
    ("with_connection", Ty::Untyped),
];

/// `attribute :name, :type` (ActiveModel::Attributes) declares a typed
/// virtual attribute backed by something other than a schema column
/// (a casted form field, a default-valued non-persisted value, …). It's
/// absent from the schema-derived attributes, so register reader, writer,
/// and presence predicate typed per the `:type` symbol — same shape as
/// `typed_store`, reusing its type map. A bare `attribute :name` with no
/// type, or an unrecognized type, falls back to `Untyped` (gradual).
/// The reader is nilable: the value is nil until written, and each of
/// these types casts nil to nil.
fn register_ar_attributes(body: &[ModelBodyItem], methods: &mut HashMap<Symbol, Ty>) {
    for (name, ty) in crate::lower::model_to_library::markers::attribute_api_decls(body) {
        let ty = ty
            .as_ref()
            .and_then(|t| api_attribute_ty(t.as_str()))
            .unwrap_or(Ty::Untyped);
        methods.entry(name.clone()).or_insert(ar_attribute_reader_ty(&ty));
        // What `super` in an overriding accessor calls (`column_accessors::rewrite_super`).
        methods.entry(Symbol::from(format!("_read_{}_raw", name.as_str()))).or_insert(ar_attribute_reader_ty(&ty));
        methods.entry(Symbol::from(format!("_write_{}_raw", name.as_str()))).or_insert(ar_attribute_reader_ty(&ty));
        let setter = Symbol::from(format!("{}=", name.as_str()));
        methods.entry(setter).or_insert(ty.clone());
        let predicate = Symbol::from(format!("{}?", name.as_str()));
        methods.entry(predicate).or_insert(Ty::Bool);
    }
}

/// The reader of an `attribute :name, :type`: the value or nil, or
/// untyped when the type is not one the registry knows.
fn ar_attribute_reader_ty(ty: &Ty) -> Ty {
    if matches!(ty, Ty::Untyped) { Ty::Untyped } else { Ty::Union { variants: vec![ty.clone(), Ty::Nil].into() } }
}

/// The type the registry seeds for the reader `name` that `item`
/// declares: an association's reader (`association_member_ty`), an
/// `attribute` reader (`register_ar_attributes`) or an `attr_accessor`
/// reader, untyped (`register_attr_accessors`).
fn synthesized_reader_ty(item: &ModelBodyItem, name: &Symbol) -> Ty {
    if let ModelBodyItem::Association { assoc, .. } = item {
        return association_member_ty(assoc).1;
    }
    crate::lower::model_to_library::markers::attribute_api_decls(std::slice::from_ref(item))
        .into_iter()
        .find(|(declared, _)| declared == name)
        .map(|(_, ty)| ar_attribute_reader_ty(&ty.as_ref().and_then(|t| api_attribute_ty(t.as_str())).unwrap_or(Ty::Untyped)))
        .unwrap_or(Ty::Untyped)
}

/// Register the flat accessors `lower::has_json` synthesizes for a
/// `has_json :settings, key: default` declaration, and re-register the
/// column reader itself as GRADUAL.
///
/// The split is deliberate. Analyze runs on source-shaped IR, where the
/// call is still Rails' two-hop `account.settings.foo?` and the object
/// between the hops has no class of its own — nothing to register a
/// method surface on. `Untyped` is the gradual escape that lets that
/// hop resolve; `lower::has_json` then rewrites it to
/// `account.settings_foo?`, whose type IS registered here, so nothing
/// untyped survives to a target. The one visible consequence: the
/// EMITTED `settings` reader returns the serialized column text
/// (`Ty::Str`) where analyze called it untyped. That is the divergence
/// the erased accessor object costs, and it is recorded in
/// `docs/pipeline/runtime.md`.
///
/// `insert`, not `or_insert`, on the column: the schema-derived pass
/// above already registered the storage type and this is deliberately
/// overriding it.
fn register_has_json(body: &[ModelBodyItem], methods: &mut HashMap<Symbol, Ty>) {
    for decl in crate::lower::has_json::has_json_decls(body) {
        methods.insert(decl.column.clone(), Ty::Untyped);
        for a in &decl.attrs {
            let flat = crate::lower::has_json::flat_name(&decl.column, &a.name);
            let ty = a.scalar.ty();
            methods.entry(flat.clone()).or_insert(ty.clone());
            methods
                .entry(Symbol::from(format!("{}?", flat.as_str())))
                .or_insert(Ty::Bool);
            methods
                .entry(Symbol::from(format!("{}=", flat.as_str())))
                .or_insert(ty);
        }
    }
}

/// `serialize :settings, coder: JSON` (Rails' attribute serialization)
/// keeps the column's storage type in the schema (`text`/`string`) but
/// the attribute reads back as whatever the coder loads: a Hash, an
/// Array, a value object. Typing the reader and writer as the storage
/// `String` makes every use of the deserialized value (`line_items.map`,
/// `settings.fetch`) a dispatch failure on `String?`. The coder is an
/// arbitrary object (`JSON`, `VersionedSerializer.column(…)`, a custom
/// class), so the honest type is the gradual one. `insert`, not
/// `or_insert`: this deliberately overrides the schema-derived type.
fn register_serialized_columns(body: &[ModelBodyItem], methods: &mut HashMap<Symbol, Ty>) {
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if method.as_str() != "serialize" {
            continue;
        }
        let name_arg = |e: &Expr| match &*e.node {
            ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
            _ => symbol_arg(e).cloned(),
        };
        for name in args.iter().map_while(name_arg) {
            methods.insert(name.clone(), Ty::Untyped);
            methods.insert(Symbol::from(format!("{}=", name.as_str())), Ty::Untyped);
            methods.insert(Symbol::from(format!("_read_{}_raw", name.as_str())), Ty::Untyped);
        }
    }
}

/// A project extension's `attribute_macros` (`crate::extensions`): a
/// class-body DSL call such as `price_column :amount, currency: :usd` or
/// `bag_columns attributes: [:total, :tax]` whose symbol arguments name
/// attributes. The schema holds a number, but the attribute reads back as
/// the DSL's value object, which is not modeled here. That is an unmodeled
/// gem boundary, so the reader and writer are gradual rather than the
/// storage type. `insert`, as for `serialize`: this deliberately overrides
/// the schema-derived type.
fn register_attribute_macros(
    body: &[ModelBodyItem],
    extensions: &crate::extensions::Extensions,
    methods: &mut HashMap<Symbol, Ty>,
) {
    use crate::extensions::MacroAttributes;
    if extensions.attribute_macros.is_empty() {
        return;
    }
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        let Some(spec) = extensions.attribute_macro(method.as_str()) else { continue };
        let mut names: Vec<Symbol> = Vec::new();
        match &spec.attributes {
            MacroAttributes::Positional => names.extend(args.iter().map_while(symbol_arg).cloned()),
            MacroAttributes::HashKey(key) => {
                for arg in args {
                    let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
                    for (k, v) in entries {
                        if symbol_arg(k).is_some_and(|k| k.as_str() == key) {
                            if let ExprNode::Array { elements, .. } = &*v.node {
                                names.extend(elements.iter().filter_map(symbol_arg).cloned());
                            }
                        }
                    }
                }
            }
        }
        for name in names {
            methods.insert(Symbol::from(format!("{}=", name.as_str())), Ty::Untyped);
            methods.insert(name, Ty::Untyped);
        }
    }
}

/// CarrierWave's `mount_uploader :image, ImageUploader` (and `mount_uploaders`
/// for a column of many). The schema holds the stored filename, but `image`
/// reads back as the uploader instance (`image.url`, `image.versions`), so the
/// reader is the uploader class and the writer takes whatever a form or a
/// `SanitizedFile` hands it. `insert`, as for `serialize`: this overrides the
/// schema-derived type. The uploader argument is optional in CarrierWave
/// (an anonymous uploader is built), and a non-constant one stays gradual.
/// The generated methods are those of `CarrierWave::Mount#mount_uploader`.
fn register_mount_uploader(body: &[ModelBodyItem], methods: &mut HashMap<Symbol, Ty>) {
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        let many = match method.as_str() {
            "mount_uploader" => false,
            "mount_uploaders" => true,
            _ => continue,
        };
        let Some(name) = args.first().and_then(symbol_arg) else { continue };
        let name = name.as_str();
        let uploader = match args.get(1).map(|a| &*a.node) {
            Some(ExprNode::Const { path }) => {
                let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                Ty::Class { id: ClassId(Symbol::from(written)), args: vec![].into() }
            }
            _ => Ty::Untyped,
        };
        // `mount_uploaders` reads an Array of uploaders.
        let reader = if many { Ty::Array { elem: std::sync::Arc::new(uploader) } } else { uploader };
        let mut put = |n: String, ty: Ty| {
            methods.insert(Symbol::from(n), ty);
        };
        put(name.to_string(), reader);
        put(format!("{name}="), Ty::Untyped);
        put(format!("{name}_url"), if many { Ty::Array { elem: std::sync::Arc::new(Ty::Str) } } else { Ty::Str });
        put(format!("{name}_cache"), Ty::Untyped);
        put(format!("{name}_cache="), Ty::Untyped);
        put(format!("remote_{name}_url"), Ty::Untyped);
        put(format!("remote_{name}_url="), Ty::Untyped);
        put(format!("remove_{name}"), Ty::Untyped);
        put(format!("remove_{name}="), Ty::Untyped);
        put(format!("remove_{name}?"), Ty::Bool);
        put(format!("remove_{name}!"), Ty::Untyped);
        put(format!("{name}_identifier"), Ty::Untyped);
        put(format!("{name}_integrity_error"), Ty::Untyped);
        put(format!("{name}_processing_error"), Ty::Untyped);
        put(format!("{name}_download_error"), Ty::Untyped);
        put(format!("{name}?"), Ty::Bool);
        put(format!("{name}_changed?"), Ty::Bool);
        put(format!("{name}_was"), Ty::Untyped);
    }
}

fn register_typed_store(body: &[ModelBodyItem], methods: &mut HashMap<Symbol, Ty>) {
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { method, block: Some(block), .. } = &*expr.node else { continue };
        if method.as_str() == "typed_store" {
            register_typed_store_decls(block, methods);
        }
    }
}

/// Walk a `typed_store` block, registering each `s.<type> :name` declaration.
/// A recursive walk (rather than assuming the block's exact node shape) finds
/// the declarations wherever they sit; only `s.<known-type> :symbol` calls
/// match, so nothing else in the block is picked up.
fn register_typed_store_decls(expr: &Expr, methods: &mut HashMap<Symbol, Ty>) {
    if let ExprNode::Send { method, args, .. } = &*expr.node {
        if let (Some(elem_ty), Some(name)) =
            (typed_store_ty(method.as_str()), args.first().and_then(symbol_arg))
        {
            // `array: true` stores a list of the column type. `any` stays
            // `Untyped` even as an array — the element is unknown, so the
            // gradual escape covers every call (`push`/`reject!`/`each`/…)
            // without depending on the Array method registry.
            let ty = if typed_store_is_array(args) && !matches!(elem_ty, Ty::Untyped) {
                Ty::Array { elem: std::sync::Arc::new(elem_ty.clone()) }
            } else if !matches!(elem_ty, Ty::Untyped | Ty::Bool) && typed_store_default_is_nil(args) {
                // The gem's reader answers nil for an attribute with no default that was never written.
                Ty::Union { variants: vec![elem_ty, Ty::Nil].into() }
            } else {
                elem_ty
            };
            methods.entry(name.clone()).or_insert(ty.clone());
            let setter = Symbol::from(format!("{}=", name.as_str()));
            methods.entry(setter).or_insert(ty);
            // typedstore generates a `name?` presence predicate for every
            // column, regardless of type — same as the schema-column loop.
            let predicate = Symbol::from(format!("{}?", name.as_str()));
            methods.entry(predicate).or_insert(Ty::Bool);
        }
    }
    expr.node.for_each_child(&mut |child| register_typed_store_decls(child, methods));
}

/// A `typed_store` column type → its Roundhouse `Ty`. `any` is the
/// untyped escape (`Ty::Untyped`); `datetime`/`time` fold into the
/// first-class `Ty::Time`. Anything unrecognized returns `None` and
/// stays unregistered.
pub(crate) fn typed_store_ty(type_method: &str) -> Option<Ty> {
    Some(match type_method {
        "string" | "text" => Ty::Str,
        "boolean" => Ty::Bool,
        "integer" | "big_integer" => Ty::Int,
        "float" | "decimal" => Ty::Float,
        "any" => Ty::Untyped,
        "datetime" | "time" => Ty::Time,
        "date" => Ty::Date,
        _ => return None,
    })
}

// Not `typed_store_ty`'s `Date`: an `attribute :x, :date` reader is still typed `Time`.
fn api_attribute_ty(type_name: &str) -> Option<Ty> {
    if type_name == "date" { Some(Ty::Time) } else { typed_store_ty(type_name) }
}

/// True when a `typed_store` declaration carries `array: true` — the
/// column stores a list of its element type rather than a scalar.
pub(crate) fn typed_store_is_array(args: &[Expr]) -> bool {
    args.iter().any(|a| {
        let ExprNode::Hash { entries, .. } = &*a.node else { return false };
        entries.iter().any(|(k, v)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "array")
                && matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: true } })
        })
    })
}

/// True when a `typed_store` declaration gives no `default:`, or `default: nil`: the attribute reads nil until written
/// (`lower::typed_store::TypedStoreAttr::nilable`).
pub(crate) fn typed_store_default_is_nil(args: &[Expr]) -> bool {
    !args.iter().any(|a| {
        let ExprNode::Hash { entries, .. } = &*a.node else { return false };
        entries.iter().any(|(k, v)| {
            (matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "default")
                || matches!(&*k.node, ExprNode::Lit { value: Literal::Str { value } } if value == "default"))
                && !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil })
        })
    })
}

fn symbol_arg(expr: &Expr) -> Option<&Symbol> {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value),
        _ => None,
    }
}


#[cfg(test)]
mod typed_store_tests {
    use super::*;
    use crate::span::Span;

    fn send(method: &str, args: Vec<Expr>, block: Option<Expr>) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from(method),
                args,
                block,
                parenthesized: false,
            },
        )
    }
    fn sym(name: &str) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } },
        )
    }
    fn unknown_item(expr: Expr) -> ModelBodyItem {
        ModelBodyItem::Unknown { expr, leading_comments: vec![], leading_blank_line: false }
    }

    #[test]
    fn registers_string_and_boolean_accessors() {
        // typed_store :settings do |s|
        //   s.string :twitter_username
        //   s.boolean :email_replies
        // end
        let block = Expr::new(
            Span::synthetic(),
            ExprNode::Seq {
                exprs: vec![
                    send("string", vec![sym("twitter_username")], None),
                    send("boolean", vec![sym("email_replies")], None),
                ],
            },
        );
        let body = vec![unknown_item(send("typed_store", vec![sym("settings")], Some(block)))];

        let mut methods: HashMap<Symbol, Ty> = HashMap::default();
        register_typed_store(&body, &mut methods);

        // string → getter + setter + presence predicate (typedstore
        // generates `name?` for every column, like a schema column).
        // No default: the reader answers nil until written.
        let nilable_str = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
        assert_eq!(methods.get(&Symbol::from("twitter_username")), Some(&nilable_str));
        assert_eq!(methods.get(&Symbol::from("twitter_username=")), Some(&nilable_str));
        assert_eq!(methods.get(&Symbol::from("twitter_username?")), Some(&Ty::Bool));
        // boolean → getter + setter + predicate
        assert_eq!(methods.get(&Symbol::from("email_replies")), Some(&Ty::Bool));
        assert_eq!(methods.get(&Symbol::from("email_replies=")), Some(&Ty::Bool));
        assert_eq!(methods.get(&Symbol::from("email_replies?")), Some(&Ty::Bool));
    }

    #[test]
    fn ignores_unknown_items_without_typed_store() {
        let body = vec![unknown_item(send("some_macro", vec![sym("x")], None))];
        let mut methods: HashMap<Symbol, Ty> = HashMap::default();
        register_typed_store(&body, &mut methods);
        assert!(methods.is_empty());
    }

    #[test]
    fn registers_any_and_array_columns() {
        // typed_store :settings do |s|
        //   s.any :keybase_signatures, array: true
        //   s.string :tags, array: true
        // end
        let array_kw = Expr::new(
            Span::synthetic(),
            ExprNode::Hash {
                entries: vec![(
                    sym("array"),
                    Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
                )],
                kwargs: true,
            },
        );
        let block = Expr::new(
            Span::synthetic(),
            ExprNode::Seq {
                exprs: vec![
                    send("any", vec![sym("keybase_signatures"), array_kw.clone()], None),
                    send("string", vec![sym("tags"), array_kw], None),
                ],
            },
        );
        let body = vec![unknown_item(send("typed_store", vec![sym("settings")], Some(block)))];

        let mut methods: HashMap<Symbol, Ty> = HashMap::default();
        register_typed_store(&body, &mut methods);

        // `any` stays the gradual escape even with `array: true` — element
        // is unknown, so Untyped (not Array<Untyped>) keeps every call live.
        assert_eq!(methods.get(&Symbol::from("keybase_signatures")), Some(&Ty::Untyped));
        assert_eq!(methods.get(&Symbol::from("keybase_signatures=")), Some(&Ty::Untyped));
        assert_eq!(methods.get(&Symbol::from("keybase_signatures?")), Some(&Ty::Bool));
        // a typed `array: true` column wraps the element type.
        assert_eq!(
            methods.get(&Symbol::from("tags")),
            Some(&Ty::Array { elem: std::sync::Arc::new(Ty::Str) })
        );
    }

    #[test]
    fn method_return_fallback_is_clobber_safe() {
        use crate::ident::TyVar;
        let mut t: HashMap<Symbol, Ty> = HashMap::default();

        // Resolved body → register the real return type.
        Analyzer::register_method_return(&mut t, &Symbol::from("to_html"), Some(&Ty::Str));
        assert_eq!(t.get(&Symbol::from("to_html")), Some(&Ty::Str));

        // Unresolved (None or Var) → register existence as a gradual escape.
        Analyzer::register_method_return(&mut t, &Symbol::from("current_vote"), None);
        assert_eq!(t.get(&Symbol::from("current_vote")), Some(&Ty::Untyped));
        Analyzer::register_method_return(
            &mut t,
            &Symbol::from("enabled"),
            Some(&Ty::Var { var: TyVar(0) }),
        );
        assert_eq!(t.get(&Symbol::from("enabled")), Some(&Ty::Untyped));

        // The fallback must never clobber a real type from another pass…
        Analyzer::register_method_return(&mut t, &Symbol::from("to_html"), None);
        assert_eq!(t.get(&Symbol::from("to_html")), Some(&Ty::Str));
        // …but a real type does upgrade a prior gradual fallback.
        Analyzer::register_method_return(&mut t, &Symbol::from("current_vote"), Some(&Ty::Bool));
        assert_eq!(t.get(&Symbol::from("current_vote")), Some(&Ty::Bool));
    }
}

#[cfg(test)]
mod rbs_ingestion_tests {
    use super::*;

    fn fn_ty_returning(ret: Ty) -> Ty {
        Ty::Fn(Box::new(FnTy {
            params: vec![].into(),
            block: None,
            ret: std::sync::Arc::new(ret),
            effects: EffectSet::default(),
        }))
    }

    #[test]
    fn analyzer_applies_rbs_signatures_to_user_class() {
        // A user class not in any Rails convention: `Settings`.
        // RBS declares `theme` returns String.
        let mut app = App::new();
        let mut settings_methods: HashMap<Symbol, Ty> = HashMap::default();
        settings_methods.insert(Symbol::from("theme"), fn_ty_returning(Ty::Str));
        app.rbs_signatures
            .insert(ClassId(Symbol::from("Settings")), settings_methods);

        let analyzer = Analyzer::new(&app);
        let settings = analyzer
            .classes
            .get(&ClassId(Symbol::from("Settings")))
            .expect("Settings class is in the analyzer's table");
        let theme = settings
            .instance_methods
            .get(&Symbol::from("theme"))
            .expect("theme method from RBS is in Settings's instance_methods");

        // Returned Ty is the Ty::Fn — the whole method type, since
        // parameterless method dispatch preserves this shape today.
        let Ty::Fn(fn_ty) = theme else {
            panic!("expected Ty::Fn for theme");
        };
        let FnTy { ret, .. } = &**fn_ty;
        assert_eq!(**ret, Ty::Str);
    }

    #[test]
    fn analyzer_rbs_signatures_overlay_the_hardcoded_catalog() {
        // If RBS declares a method that also exists in the Rails
        // catalog, RBS wins (inserted last). Demonstrate by
        // overriding `find` on a model.
        let mut app = App::new();
        let model_name = ClassId(Symbol::from("Article"));
        let mut article_methods: HashMap<Symbol, Ty> = HashMap::default();
        // Pretend Article is a user class with a custom `find` that
        // returns a plain String (nonsense, but easy to detect).
        article_methods.insert(Symbol::from("find"), fn_ty_returning(Ty::Str));
        app.rbs_signatures.insert(model_name.clone(), article_methods);

        let analyzer = Analyzer::new(&app);
        let article = analyzer
            .classes
            .get(&model_name)
            .expect("Article class is in the analyzer's table");
        let find = article
            .instance_methods
            .get(&Symbol::from("find"))
            .expect("find method from RBS is in Article's instance_methods");

        // The RBS override is present with the user-declared return.
        let Ty::Fn(fn_ty) = find else {
            panic!("expected Ty::Fn for find override");
        };
        let FnTy { ret, .. } = &**fn_ty;
        assert_eq!(**ret, Ty::Str);
    }

    #[test]
    fn analyzer_with_no_rbs_signatures_is_unchanged() {
        // Regression guard: an App with an empty rbs_signatures
        // produces the same analyzer state as a default App.
        let app = App::new();
        let analyzer = Analyzer::new(&app);
        // Just confirm the hardcoded entries survived.
        assert!(analyzer
            .classes
            .contains_key(&ClassId(Symbol::from("ApplicationController"))));
        assert!(analyzer
            .classes
            .contains_key(&ClassId(Symbol::from("ActiveModel::Errors"))));
    }
}

/// Whether `action`'s body, parameter defaults, or any transitively expanded
/// `predicate_bodies` helper they call read or write any ivar named in
/// `candidates`. Used by Phase B′ (`typing: concern splice`) to skip re-typing
/// concern-spliced actions when none of the newly-filled plain ivars from
/// `concern_ivar_env` can influence typing.
fn action_touches_any_ivar(
    action: &crate::dialect::Action,
    candidates: &[(&Symbol, &Ty)],
    predicates_by_name: &HashMap<&Symbol, Vec<&Expr>>,
) -> bool {
    fn matches_any(name: &Symbol, candidates: &[(&Symbol, &Ty)]) -> bool {
        candidates.iter().any(|(k, _)| *k == name)
    }
    fn expr_touches<'a>(
        expr: &'a crate::expr::Expr,
        candidates: &[(&Symbol, &Ty)],
        predicates_by_name: &HashMap<&'a Symbol, Vec<&'a Expr>>,
        visited_predicates: &mut HashSet<&'a Symbol>,
    ) -> bool {
        use crate::expr::{ExprNode, LValue};
        let direct = match &*expr.node {
            ExprNode::Ivar { name } => matches_any(name, candidates),
            ExprNode::Assign { target: LValue::Ivar { name }, .. }
            | ExprNode::OpAssign { target: LValue::Ivar { name }, .. } => matches_any(name, candidates),
            ExprNode::MultiAssign { targets, .. } => targets
                .iter()
                .any(|t| matches!(t, LValue::Ivar { name } if matches_any(name, candidates))),
            ExprNode::Defined { operand } => {
                expr_touches(operand, candidates, predicates_by_name, visited_predicates)
            }
            ExprNode::Send { method, .. } => {
                if let Some((key, bodies)) = predicates_by_name.get_key_value(method)
                    && visited_predicates.insert(*key)
                {
                    bodies.iter().any(|body| {
                        expr_touches(body, candidates, predicates_by_name, visited_predicates)
                    })
                } else {
                    false
                }
            }
            _ => false,
        };
        if direct {
            return true;
        }
        let mut found = false;
        expr.node.for_each_child(&mut |child| {
            if !found && expr_touches(child, candidates, predicates_by_name, visited_predicates) {
                found = true;
            }
        });
        found
    }
    let mut visited_predicates: HashSet<&Symbol> = HashSet::default();
    expr_touches(&action.body, candidates, predicates_by_name, &mut visited_predicates)
        || action.opt_params.iter().any(|(_, default)| {
            expr_touches(default, candidates, predicates_by_name, &mut visited_predicates)
        })
        || action.kw_params.iter().any(|(_, default)| {
            default.as_ref().is_some_and(|d| {
                expr_touches(d, candidates, predicates_by_name, &mut visited_predicates)
            })
        })
}

/// module → the union of every INCLUDING controller's ivar environment,
/// closed transitively over nested includes (the same closure the Phase A
/// splice walks).
///
/// One copy, called from two places: the concern module's own body typing,
/// and the reseed of the copies `splice_concerns_into_controllers` cut into
/// each includer. A second copy is how the rule drifts — and the two
/// callers genuinely need the same answer, because the module body and its
/// spliced copies are the same code.
fn concern_ivar_env_of(
    app: &App,
    controller_ivar_env: &HashMap<ClassId, HashMap<Symbol, Ty>>,
    module_includes: &HashMap<ClassId, Vec<ClassId>>,
) -> HashMap<ClassId, HashMap<Symbol, Ty>> {
            let mut out: HashMap<ClassId, HashMap<Symbol, Ty>> = HashMap::default();
        let by_name: HashMap<&ClassId, &Controller> =
            app.controllers.iter().map(|c| (&c.name, c)).collect();
        for controller in &app.controllers {
            let Some(env) = controller_ivar_env.get(&controller.name) else { continue };
            // The includer may be an ANCESTOR. campfire puts
            // `include TrackedRoomVisit` on ApplicationController,
            // which has no `@room` — but the concern's
            // `remember_last_room_visited` is a before_action on
            // the Rooms controllers, which do. A concern included
            // high in the chain runs on every controller below it,
            // so every one of those environments is a source.
            let mut queue: Vec<ClassId> = controller_includes(controller);
            {
                let mut cursor = controller.parent.clone();
                for _ in 0..32 {
                    let Some(pid) = cursor else { break };
                    let Some(parent) = by_name.get(&pid) else { break };
                    queue.extend(controller_includes(parent));
                    cursor = parent.parent.clone();
                }
            }
            let mut seen: BTreeSet<ClassId> = queue.iter().cloned().collect();
            let mut qi = 0;
            while qi < queue.len() {
                let m = queue[qi].clone();
                qi += 1;
                if let Some(nested) = module_includes.get(&m) {
                    for n in nested {
                        if seen.insert(n.clone()) {
                            queue.push(n.clone());
                        }
                    }
                }
                let entry = out.entry(m).or_default();
                for (k, v) in env {
                    if v.is_open() {
                        continue;
                    }
                    let merged = match entry.remove(k) {
                        Some(prev) if prev == *v => prev,
                        Some(prev) => crate::analyze::body::union_of(prev, v.clone()),
                        None => v.clone(),
                    };
                    entry.insert(k.clone(), merged);
                }
            }
        }
    out
}

/// controller → the union of every DESCENDANT controller's ivar
/// environment (not its own), for the methods it defines and they inherit.
fn descendant_ivar_env_of(
    app: &App,
    controller_ivar_env: &HashMap<ClassId, HashMap<Symbol, Ty>>,
) -> HashMap<ClassId, HashMap<Symbol, Ty>> {
    let parent_of: HashMap<&ClassId, &ClassId> =
        app.controllers.iter().filter_map(|c| c.parent.as_ref().map(|p| (&c.name, p))).collect();
    let mut out: HashMap<ClassId, HashMap<Symbol, Ty>> = HashMap::default();
    for controller in &app.controllers {
        let Some(env) = controller_ivar_env.get(&controller.name) else { continue };
        let mut cursor = parent_of.get(&controller.name).copied();
        for _ in 0..32 {
            let Some(ancestor) = cursor else { break };
            let entry = out.entry(ancestor.clone()).or_default();
            for (k, v) in env {
                if v.is_open() {
                    continue;
                }
                let merged = match entry.remove(k) {
                    Some(prev) if prev == *v => prev,
                    Some(prev) => crate::analyze::body::union_of(prev, v.clone()),
                    None => v.clone(),
                };
                entry.insert(k.clone(), merged);
            }
            cursor = parent_of.get(ancestor).copied();
        }
    }
    out
}

/// Register the stdlib class surface into a caller-built registry — the
/// same table [`Analyzer::new`] folds in.
///
/// Exists for a gate rather than for the pipeline:
/// `tests/runtime_src_integration.rs` types every `runtime/ruby/` body
/// against a registry it assembles from the paired `.rbs` files, and
/// without this that registry is strictly poorer than the one those
/// same files meet once they land in an emitted tree. The gap it
/// invents is not hypothetical — `rescue => e; e.message` typed as
/// unknown there and as `String` everywhere else, which reads as "the
/// runtime file is wrong" when the registry was.
pub fn register_stdlib_classes(
    classes: &mut crate::det::HashMap<crate::ident::ClassId, ClassInfo>,
) {
    registry::stdlib::register(classes);
}

/// Every expression whose value a method body can return: the tail,
/// through `if`/`case`/`begin`-`rescue` arms, plus the value of each
/// `return` anywhere in the body outside a block. A raising arm returns
/// nothing and contributes no leaf.
/// `name.constantize.instantiate(attrs)`, or what `lower::record_snapshot`
/// makes of it: a record rebuilt from a class NAME and raw attributes.
fn snapshot_rebuild(e: &Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node else { return false };
    match method.as_str() {
        "instantiate_named" => args.len() == 2,
        "instantiate" => args.len() == 1
            && matches!(&*recv.node, ExprNode::Send { method, args, .. }
                if method.as_str() == "constantize" && args.is_empty()),
        _ => false,
    }
}

/// Whether [`Analyzer::returns_block_value`] can hold for a body: it has
/// a block parameter to hand on, or a `yield` somewhere.
fn may_return_block_value(body: &Expr, block_param: Option<&Symbol>) -> bool {
    block_param.is_some() || mentions_yield(body)
}

/// Whether `body` has a `yield` anywhere.
fn mentions_yield(body: &Expr) -> bool {
    let mut found = matches!(&*body.node, ExprNode::Yield { .. });
    body.node.for_each_child(&mut |c| found = found || mentions_yield(c));
    found
}

/// Locals every assignment of which in `body` is a bare `yield` — a
/// method's own copy of its block's value (`records = yield; …; records`).
fn yield_only_locals(body: &Expr) -> crate::det::HashSet<Symbol> {
    fn walk(
        e: &Expr,
        yields: &mut crate::det::HashSet<Symbol>,
        other: &mut crate::det::HashSet<Symbol>,
        shadowed: &crate::det::HashSet<Symbol>,
    ) {
        match &*e.node {
            ExprNode::Lambda { extra_params, params, rest_param, body, .. } => {
                let mut lambda_locals = shadowed.clone();
                lambda_locals.extend(params.iter().cloned());
                lambda_locals.extend(extra_params.iter().map(|param| param.name.clone()));
                if let Some(param) = rest_param {
                    lambda_locals.insert(param.clone());
                }
                walk(body, yields, other, &lambda_locals);
            }
            ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } => {
                if !shadowed.contains(name) {
                    if matches!(&*value.node, ExprNode::Yield { args, .. } if args.is_empty()) {
                        yields.insert(name.clone());
                    } else {
                        other.insert(name.clone());
                    }
                }
                walk(value, yields, other, shadowed);
            }
            ExprNode::MultiAssign { targets, value } => {
                for t in targets {
                    if let crate::expr::LValue::Var { name, .. } = t {
                        if !shadowed.contains(name) {
                            other.insert(name.clone());
                        }
                    }
                }
                walk(value, yields, other, shadowed);
            }
            _ => e.node.for_each_child(&mut |c| walk(c, yields, other, shadowed)),
        }
    }
    let mut yields = crate::det::HashSet::default();
    let mut other = crate::det::HashSet::default();
    walk(body, &mut yields, &mut other, &crate::det::HashSet::default());
    yields.retain(|n| !other.contains(n));
    yields
}

#[cfg(test)]
mod yield_only_local_tests {
    use super::*;
    use crate::span::Span;

    #[test]
    fn captured_writes_in_lambdas_disqualify_yield_only_locals() {
        let name = Symbol::from("records");
        let assign = |value| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: name.clone() },
                    value,
                },
            )
        };
        let yield_value = Expr::new(Span::synthetic(), ExprNode::Yield { args: vec![] });
        let replacement = Expr::new(
            Span::synthetic(),
            ExprNode::Array { elements: vec![], style: Default::default() },
        );
        let lambda = Expr::new(
            Span::synthetic(),
            ExprNode::Lambda {
                extra_params: vec![],
                rest_param: None,
                params: vec![],
                block_param: None,
                block_locals: Vec::new(),
                body: assign(replacement),
                block_style: Default::default(),
            },
        );
        let body = Expr::new(
            Span::synthetic(),
            ExprNode::Seq { exprs: vec![assign(yield_value), lambda] },
        );

        assert!(!yield_only_locals(&body).contains(&name));
    }
}

pub(crate) fn return_leaves(body: &Expr) -> Vec<&Expr> {
    value_leaves(body, true)
}

fn value_leaves(body: &Expr, include_returns: bool) -> Vec<&Expr> {
    fn tails<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
        match &*e.node {
            ExprNode::If { then_branch, else_branch, .. } => {
                tails(then_branch, out);
                tails(else_branch, out);
            }
            ExprNode::Case { arms, .. } => arms.iter().for_each(|a| tails(&a.body, out)),
            ExprNode::Seq { exprs } if !exprs.is_empty() => tails(exprs.last().unwrap(), out),
            ExprNode::BeginRescue { body, rescues, else_branch, .. } => {
                tails(else_branch.as_deref().unwrap_or(body), out);
                rescues.iter().for_each(|r| tails(&r.body, out));
            }
            ExprNode::Return { .. } => {}
            ExprNode::Raise { .. } => {}
            _ => out.push(e),
        }
    }
    fn returns<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
        match &*e.node {
            // A block's `return`/`next` is not the method's.
            ExprNode::Lambda { .. } => {}
            ExprNode::Return { value } => {
                tails(value, out);
                returns(value, out);
            }
            _ => e.node.for_each_child(&mut |c| returns(c, out)),
        }
    }
    let mut out = Vec::new();
    tails(body, &mut out);
    if include_returns { returns(body, &mut out); }
    out
}

/// A method that returns a fixed-length array whose positions hold
/// DIFFERENT types — `[cache_votes(scope), show_more]` — returns a
/// tuple, and callers destructure it that way (`@stories, @show_more =
/// paginate(…)`). The literal itself stays `Array[A | B]` inside the
/// body; only the boundary says which position is which, the way the
/// harvest draws `Relation` and `Class[C]` there. Without it the union
/// reaches every target of the destructuring: lobsters' `@stories`
/// was `Array[Story] | bool`, and `render json: @stories` had nothing
/// to serialize.
///
/// All or nothing: every return leaf must be an array literal of the
/// same length (two or more), with no splat, and some position must
/// actually differ from another — a uniform literal is an ordinary
/// `Array[T]`.
pub(crate) fn tuple_return_ty(body: &Expr) -> Option<Ty> {
    let leaves = return_leaves(body);
    let mut positions: Option<Vec<Ty>> = None;
    for leaf in leaves {
        let ExprNode::Array { elements, .. } = &*leaf.node else { return None };
        if elements.len() < 2 || elements.iter().any(|e| matches!(&*e.node, ExprNode::Splat { .. })) {
            return None;
        }
        let tys: Vec<Ty> = elements.iter().map(Analyzer::class_object_expr_ty).collect::<Option<_>>()?;
        if tys.iter().any(|t| matches!(t, Ty::Var { .. })) {
            return None;
        }
        positions = Some(match positions {
            None => tys,
            Some(prev) if prev.len() == tys.len() => {
                prev.into_iter().zip(tys).map(|(a, b)| crate::analyze::body::union_of(a, b)).collect()
            }
            Some(_) => return None,
        });
    }
    let elems = positions?;
    let first = &elems[0];
    if elems.iter().all(|t| t == first) {
        return None;
    }
    Some(Ty::Tuple { elems: elems.into() })
}

#[cfg(test)]
mod keyword_splat_tests {
    use super::*;

    /// `f(**{kind: :x, keys: codes}.merge(options))` against
    /// `def f(kind:, keys:, only: nil)`: the literal's keys are typed from
    /// the literal, but the splat merges over them, so each also takes the
    /// splat's value type; an unnamed keyword takes only the splat's.
    #[test]
    fn a_merged_splat_joins_the_literal_keys_and_fills_the_rest() {
        let shape = ParamShape {
            slots: vec![
                (Symbol::from("kind"), ParamKind::Keyword { required: true }),
                (Symbol::from("keys"), ParamKind::Keyword { required: true }),
                (Symbol::from("only"), ParamKind::Keyword { required: false }),
            ],
            keywords_by_kind: true,
        };
        let hash = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Str) };
        let keys = vec![
            (Symbol::from("kind"), Ty::Sym),
            (Symbol::from("keys"), Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
        ];
        let placed = Analyzer::bind_keyword_group(&shape, &[hash], &keys, Some(&Ty::Bool))
            .expect("placed");
        assert_eq!(
            placed,
            vec![
                union_of(Ty::Sym, Ty::Bool),
                union_of(Ty::Array { elem: std::sync::Arc::new(Ty::Str) }, Ty::Bool),
                Ty::Bool,
            ]
        );
        let unsplatted = Analyzer::bind_keyword_group(&shape, &[Ty::Untyped], &keys, None)
            .expect("placed");
        assert_eq!(unsplatted[0], Ty::Sym, "without a splat the literal stands alone");
    }
}

/// Does `body` call `super` anywhere (bare or with arguments)?
/// The implicit-self calls `expr` makes on every run: not under a branch, a block, the right of `&&`/`||`, a
/// `rescue`d body or past a statement that may `return`. A call both branches of an `if` make counts.
fn must_self_calls(expr: &Expr, out: &mut BTreeSet<Symbol>) {
    match &*expr.node {
        // A `respond_to` arm runs on every render of its format's view: the view is rendered from that arm.
        ExprNode::Send { recv: None, method, block: Some(block), .. } if method.as_str() == "respond_to" => {
            if let ExprNode::Lambda { body, params, .. } = &*block.node {
                for arm in format_arms(body, params.first()) {
                    must_self_calls(arm, out);
                }
            }
        }
        ExprNode::Send { recv, method, args, .. } => {
            match recv {
                None => {
                    out.insert(method.clone());
                }
                Some(r) if matches!(&*r.node, ExprNode::SelfRef) => {
                    out.insert(method.clone());
                }
                Some(r) => must_self_calls(r, out),
            }
            must_in_order(args.iter(), out);
        }
        ExprNode::Seq { exprs } => {
            for e in exprs {
                must_self_calls(e, out);
                if may_return(e) {
                    break;
                }
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            must_self_calls(cond, out);
            let (mut then_calls, mut else_calls) = (BTreeSet::new(), BTreeSet::new());
            must_self_calls(then_branch, &mut then_calls);
            must_self_calls(else_branch, &mut else_calls);
            out.extend(then_calls.intersection(&else_calls).cloned());
        }
        ExprNode::BoolOp { left, .. } => must_self_calls(left, out),
        ExprNode::Assign { value, .. } | ExprNode::Return { value } | ExprNode::Cast { value, .. } => {
            must_self_calls(value, out)
        }
        ExprNode::Let { value, body, .. } => {
            must_self_calls(value, out);
            if !may_return(value) {
                must_self_calls(body, out);
            }
        }
        ExprNode::Array { elements, .. } => must_in_order(elements.iter(), out),
        ExprNode::Hash { entries, .. } => must_in_order(entries.iter().flat_map(|(k, v)| [k, v]), out),
        ExprNode::StringInterp { parts } => must_in_order(
            parts.iter().filter_map(|part| match part {
                crate::expr::InterpPart::Expr { expr } => Some(expr),
                _ => None,
            }),
            out,
        ),
        ExprNode::MultiAssign { value, .. } => must_self_calls(value, out),
        ExprNode::OpAssign { op, value, .. }
            if !matches!(op, crate::expr::OpAssignOp::OrOr | crate::expr::OpAssignOp::AndAnd) =>
        {
            must_self_calls(value, out)
        }
        _ => {}
    }
}

/// Eagerly evaluated children, in order, up to one that may `return`: what follows it may not run.
fn must_in_order<'a>(children: impl Iterator<Item = &'a Expr>, out: &mut BTreeSet<Symbol>) {
    for child in children {
        must_self_calls(child, out);
        if may_return(child) {
            break;
        }
    }
}

/// The bodies of a `respond_to` block's `format.<type> { … }` arms.
fn format_arms<'a>(body: &'a Expr, collector: Option<&Symbol>) -> Vec<&'a Expr> {
    let stmts: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    stmts
        .into_iter()
        .filter_map(|stmt| match &*stmt.node {
            // Only the collector's own arms: another block in the respond_to body (`[].each { … }`) may never run.
            ExprNode::Send { recv: Some(recv), block: Some(block), .. }
                if matches!(&*recv.node, ExprNode::Var { name, .. } if Some(name) == collector) =>
            {
                match &*block.node {
                    ExprNode::Lambda { body, .. } => Some(body),
                    _ => None,
                }
            }
            _ => None,
        })
        .collect()
}

/// Whether `expr` holds a `return` outside any block or lambda, which may end the method before what follows it.
fn may_return(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Return { .. } => true,
        ExprNode::Lambda { .. } => false,
        _ => {
            let mut found = false;
            expr.node.for_each_child(&mut |child| found = found || may_return(child));
            found
        }
    }
}

fn expr_calls_super(body: &Expr) -> bool {
    let mut found = matches!(&*body.node, ExprNode::Super { .. });
    body.node.for_each_child(&mut |c| found = found || expr_calls_super(c));
    found
}

#[cfg(test)]
mod concern_method_snapshot_tests {
    use super::*;
    use crate::dialect::{AccessorKind, LibraryClass, MethodReceiver, MethodVisibility};
    use crate::effect::EffectSet;
    use crate::span::Span;

    fn nil() -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
    }

    pub(super) fn method(name: &str) -> MethodDef {
        MethodDef {
            visibility: MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name: Symbol::from(name),
            receiver: MethodReceiver::Instance,
            params: vec![],
            body: nil(),
            signature: None,
            effects: EffectSet::default(),
            enclosing_class: None,
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        }
    }

    pub(super) fn module(name: &str, includes: &[&str], methods: Vec<MethodDef>) -> LibraryClass {
        LibraryClass {
            is_module: true,
            ran: crate::class_body::ClassBody::of_includes(includes.iter().map(|n| ClassId(Symbol::from(*n))).map(crate::dialect::Include::generated)),
            ..LibraryClass::new(ClassId(Symbol::from(name)))
        }.with_methods(methods)
    }

    fn mixin_item(kind: &str, name: &str) -> ControllerBodyItem {
        ControllerBodyItem::Unknown {
            expr: Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from(kind),
                    args: vec![Expr::new(
                        Span::synthetic(),
                        ExprNode::Const { path: vec![Symbol::from(name)] },
                    )],
                    block: None,
                    parenthesized: false,
                },
            ),
            leading_comments: vec![],
            leading_blank_line: false,
        }
    }

    fn controller(name: &str, includes: &[&str]) -> Controller {
        Controller {
            name: ClassId(Symbol::from(name)),
            parent: None,
            parent_span: Span::synthetic(),
            body: includes.iter().map(|n| mixin_item("include", n)).collect(),
            layout: crate::dialect::LayoutDecl::Inherit,
            sibling_classes: vec![],
            csp_header: false,
            enclosing_nesting: vec![],
            scope_const_barriers: vec![],
        }
    }

    fn includes_of(app: &App) -> HashMap<ClassId, Vec<ClassId>> {
        app.library_classes
            .iter()
            .filter(|lc| lc.is_module)
            .map(|lc| (lc.name.clone(), lc.cloned_includes()))
            .collect()
    }

    fn names(snapshot: &HashMap<ClassId, Vec<MethodDef>>) -> BTreeSet<String> {
        snapshot.keys().map(|id| id.0.as_str().to_string()).collect()
    }

    #[test]
    fn snapshot_clones_only_the_controller_include_closure() {
        let mut app = App::default();
        app.library_classes = vec![
            module("Auth", &[], vec![method("keep")]),
            module("Bundle", &["Extra"], vec![method("early")]),
            module("Extra", &[], vec![method("from_extra")]),
            module("Prepended", &[], vec![method("prepended")]),
            module("Orphan", &[], vec![method("from_orphan")]),
            LibraryClass {
                is_module: false,
                ..module("Service", &[], vec![method("service_method")])
            },
            module("Bundle", &["Extra"], vec![method("later_wins")]),
        ];
        app.controllers = vec![
            controller("ApplicationController", &["Auth"]),
            controller("WidgetsController", &["Bundle", "Service"]),
        ];
        app.controllers[1].body.push(mixin_item("prepend", "Prepended"));
        let includes = includes_of(&app);
        let snapshot = controller_concern_method_snapshot(&app, &includes);
        assert_eq!(
            names(&snapshot),
            BTreeSet::from(["Auth".into(), "Bundle".into(), "Extra".into(), "Prepended".into()])
        );
        assert_eq!(snapshot[&ClassId(Symbol::from("Bundle"))][0].name.as_str(), "later_wins");
        app.library_classes[2].method_at_mut(0).name = Symbol::from("mutated");
        assert_eq!(snapshot[&ClassId(Symbol::from("Extra"))][0].name.as_str(), "from_extra");
    }

    #[test]
    fn a_later_reopening_without_includes_drops_the_earlier_include() {
        let mut app = App::default();
        app.library_classes = vec![
            module("A", &["B"], vec![method("first")]),
            module("B", &[], vec![method("bee")]),
            module("A", &[], vec![method("second")]),
        ];
        app.controllers = vec![controller("ThingsController", &["A"])];
        let snapshot = controller_concern_method_snapshot(&app, &includes_of(&app));
        assert_eq!(names(&snapshot), BTreeSet::from(["A".into()]));
        assert_eq!(snapshot[&ClassId(Symbol::from("A"))][0].name.as_str(), "second");
    }
}

#[cfg(test)]
mod ordered_worker_tests;

#[cfg(test)]
mod guessed_receiver_site_tests {
    use super::concern_method_snapshot_tests::{method, module};
    use super::*;

    fn unknown_site(name: &str, args: Vec<Ty>, recv: SiteRecv) -> SendSite {
        (unknown_receiver(), Symbol::from(name), args, SiteKeywords { group: false, positional: None, keys: Vec::new(), splat: None, anonymous_forward: false, forwarded: Vec::new(), loose: LooseArgs::default() }, recv, None)
    }

    #[test]
    fn calls_that_hand_on_other_parameters_are_one_call_reached_from_each() {
        let mut app = App::default();
        app.pins_unresolved_params = true;
        app.library_classes = vec![module("A", &[], vec![method("go")]), module("B", &[], vec![method("go")])];
        let from = |class: &str| ((ClassId(Symbol::from(class)), Symbol::from("run"), MethodReceiver::Instance), 0);
        let sites = ["A", "B", "C"].map(|caller| {
            let mut site = unknown_site("go", vec![Ty::Untyped], SiteRecv::Instance);
            site.3.forwarded = vec![(0, from(caller))];
            site
        });
        let refs: Vec<&SendSite> = sites.iter().collect();
        let guesses = GuessedSites::of(&refs, &app);
        let calls = guesses.calls();
        assert_eq!(calls.len(), 2, "one call of each class, not one for each caller");
        let [(0, junction)] = calls[0].1.3.forwarded.as_slice() else { panic!("{:?}", calls[0].1.3.forwarded) };
        assert!(is_junction(&junction.0));
        assert_eq!(guesses.forwards, ["A", "B", "C"].map(|caller| (from(caller), junction.clone())));
    }

    #[test]
    fn a_repeated_untyped_call_is_expanded_once_per_defining_class() {
        let mut app = App::default();
        app.pins_unresolved_params = true;
        app.library_classes = vec![module("A", &[], vec![method("go")]), module("B", &[], vec![method("go")])];
        let sites = [
            unknown_site("go", vec![Ty::Int], SiteRecv::Instance),
            unknown_site("go", vec![Ty::Int], SiteRecv::Instance),
            unknown_site("go", vec![Ty::Str], SiteRecv::Instance),
            unknown_site("nobody", vec![Ty::Int], SiteRecv::Instance),
            unknown_site("go", vec![Ty::Int], SiteRecv::Class),
            unknown_site("go", vec![Ty::Str], SiteRecv::Instance),
        ];
        let refs: Vec<&SendSite> = sites.iter().collect();
        let got: Vec<(String, Vec<Ty>, SiteRecv)> =
            GuessedSites::of(&refs, &app).calls().into_iter().map(|(class, site)| (class.0.as_str().to_string(), site.2.clone(), site.4)).collect();
        let row = |class: &str, ty: Ty, recv: SiteRecv| (class.to_string(), vec![ty], recv);
        assert_eq!(
            got,
            [
                row("A", Ty::Int, SiteRecv::Instance),
                row("B", Ty::Int, SiteRecv::Instance),
                row("A", Ty::Str, SiteRecv::Instance),
                row("B", Ty::Str, SiteRecv::Instance),
                row("A", Ty::Int, SiteRecv::Class),
                row("B", Ty::Int, SiteRecv::Class),
            ]
        );
    }
}

#[cfg(test)]
mod finder_reopening_tests {
    use super::*;

    fn check(library: bool) {
        let owner = if library { "LookupService" } else { "Category" };
        let parent = if library { "LookupParent" } else { "ActiveRecord::Base" };
        let root = if library { "app/services" } else { "app/models" };
        let methods = "def self.find_by_name(value); 'source finder'; end\ndef self.find_by_name!(value); 'source finder'; end\ndef self.find_by(attributes); 'source finder'; end\ndef self.find_by!(attributes); 'source finder'; end\n";
        let first = if library {
            format!("class {owner} < {parent}; end\nclass {owner}\n{methods}end\n")
        } else { format!("class {owner} < {parent}\n{methods}end\n") };
        let second = if library { format!("class {owner}\ninclude MissingFinderExtension\nend\n") }
            else { format!("class {owner} < {parent}\ninclude MissingFinderExtension\nend\n") };
        let mut failures = Vec::new();
        for reverse in [false, true] {
            let (a,b) = if reverse { (&second,&first) } else { (&first,&second) };
            let tree = [
                ("db/schema.rb".to_owned(), "ActiveRecord::Schema.define do\ncreate_table(:categories) { |t| t.string :name }\nend\n".to_owned()),
                ("app/models/lookup_parent.rb".to_owned(), "class LookupParent < ActiveRecord::Base\nself.table_name='categories'\nend\n".to_owned()),
                (format!("{root}/first.rb"), a.clone()),
                (format!("{root}/second.rb"), b.clone()),
            ].into_iter().map(|(p,s)| (std::path::PathBuf::from(p),s.into_bytes())).collect();
            let app = crate::ingest::ingest_app_from_tree(tree).unwrap();
            let resolver = app.const_resolver.for_sources(&app.sources);
            let classes = source_finder_classes(&app,&resolver);
            for name in ["find_by_name","find_by_name!","find_by","find_by!"] {
                let id=ClassId(Symbol::from(owner));let method=Symbol::from(name);
                if !ClassInfo::class_method_ownership_unknown(&classes,&id,&method)
                    || ClassInfo::source_class_method_owner(&classes,&id,&method).is_some()
                { failures.push(format!("order={reverse}, {name} has a selected owner")); }
            }
        }
        assert!(failures.is_empty(),"{}",failures.join("\n"));
    }

    #[test]
    fn source_finder_reopenings_are_ambiguous_in_both_model_orders() { check(false); }
    #[test]
    fn source_finder_reopenings_are_ambiguous_in_both_library_orders() { check(true); }
}

/// Whether any class/model/controller/test body or load-time statement defines
/// `is_a?` / `kind_of?` dynamically (`define_method`, `define_singleton_method`,
/// `alias_method`, nested `def`), via a model `ModelBodyItem::Alias` (keyword
/// `alias` or unresolved `alias_method` in a model or concern `included do`),
/// via a controller `ClassMethod`, or inside a test module/inner class. Regular
/// `def` and unrolled `define_method` loops enter
/// `ClassInfo::source_{instance,class}_methods` and are checked lazily in
/// `BodyTyper::has_custom_is_a`. Note: method bodies are not scanned for
/// runtime `self.class.define_method(:is_a?)`.
fn app_defines_dynamic_is_a(app: &App) -> bool {
    fn expr_defines_custom_is_a(expr: &Expr) -> bool {
        if expr
            .nested_def()
            .is_some_and(|def| matches!(def.name.as_str(), "is_a?" | "kind_of?"))
        {
            return true;
        }
        if let ExprNode::Send { method, args, .. } = &*expr.node
            && matches!(
                method.as_str(),
                "define_method" | "define_singleton_method" | "alias_method"
            )
            && let Some(first) = args.first()
        {
            let target = match &*first.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str()),
                ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.as_str()),
                _ => None,
            };
            if matches!(target, Some("is_a?" | "kind_of?")) {
                return true;
            }
        }
        let mut found = false;
        expr.node.for_each_child(&mut |child| {
            if !found && expr_defines_custom_is_a(child) {
                found = true;
            }
        });
        found
    }

    app.library_classes
        .iter()
        .any(|lc| lc.calls().any(expr_defines_custom_is_a))
        || app.models.iter().any(|model| {
            model.body.iter().any(|item| match item {
                ModelBodyItem::Alias { new, .. } => matches!(new.as_str(), "is_a?" | "kind_of?"),
                ModelBodyItem::Unknown { expr, .. } => expr_defines_custom_is_a(expr),
                _ => false,
            })
        })
        || app.controllers.iter().any(|ctl| {
            ctl.body.iter().any(|item| match item {
                crate::dialect::ControllerBodyItem::ClassMethod { method, .. } => {
                    matches!(method.name.as_str(), "is_a?" | "kind_of?")
                }
                crate::dialect::ControllerBodyItem::Unknown { expr, .. } => {
                    expr_defines_custom_is_a(expr)
                }
                _ => false,
            })
        })
        || app.test_modules.iter().any(|tm| {
            tm.helpers
                .iter()
                .any(|m| matches!(m.name.as_str(), "is_a?" | "kind_of?"))
                || tm.inner_classes.iter().any(|lc| {
                    lc.methods()
                        .any(|m| matches!(m.name.as_str(), "is_a?" | "kind_of?"))
                        || lc.calls().any(expr_defines_custom_is_a)
                })
        })
        || app.file_programs.iter().any(|fp| {
            fp.items.iter().any(|item| {
                matches!(item, crate::app::ProgramItem::Statement(expr) if expr_defines_custom_is_a(expr))
            })
        })
        || app.boot_program.iter().any(expr_defines_custom_is_a)
}

#[cfg(feature = "memory-census")]
impl Analyzer {
    /// Drop the analyzer one field at a time and report what each held
    /// (`ROUNDHOUSE_MEMORY_CENSUS=1`), keeping the class registry the
    /// lowerings read, as [`Analyzer::into_class_registry`] does; its size
    /// is measured on a copy. Destructured without `..`, so a new field has
    /// to be listed here; `Copy` fields own no heap.
    pub fn census_drop(self) -> HashMap<ClassId, ClassInfo> {
        let Analyzer { classes, module_self_types, upload_array_fields, materialized_associations, inferred_params, open_param_slots, pinned_param_slots, sidecar_slots, defaulted_param_slots, seeding_unseen_params: _, deferring_pending_slots: _, unseen_or_assign_classes, test_call_arities, declared_signatures, adapter, concern_folded, host_folded, inquirers, i18n, helper_modules, helper_index, open_classes, refined_action_bindings, action_names, const_resolver, source_indexed, typed_constants, data_factories, class_factories, constant_predicates, data_factories_without_custom_initialize, strict_descendants_index, view_seeds, callers_by_target, controller_action_meta_cache, fixpoint_rounds, fixpoint_checks, settle, written_ivars, class_ivar_writes, site_cache, retyped_since_unify, settled_constants, surveys, retyped_since_survey, unify_memo, session_key_types, ractor_lowered: _, native_object_extend: _, app_defines_as_json: _, app_defines_custom_is_a: _, predicate_bodies, relation_params, class_object_params, class_object_readers, sole_includers, pagy_wrappers, pagy_default_limit: _ } = self;
        let mut freed: Vec<(&str, i64)> = vec![
            ("classes (kept)", crate::memory_census::live_delta(|| classes.clone())),
            ("module_self_types", crate::memory_census::freed_by(|| drop(module_self_types))),
            ("upload_array_fields", crate::memory_census::freed_by(|| drop(upload_array_fields))),
            ("materialized_associations", crate::memory_census::freed_by(|| drop(materialized_associations))),
            ("inferred_params", crate::memory_census::freed_by(|| drop(inferred_params))),
            ("open_param_slots", crate::memory_census::freed_by(|| drop(open_param_slots))),
            ("pinned_param_slots", crate::memory_census::freed_by(|| drop(pinned_param_slots))),
            ("sidecar_slots", crate::memory_census::freed_by(|| drop(sidecar_slots))),
            ("defaulted_param_slots", crate::memory_census::freed_by(|| drop(defaulted_param_slots))),
            ("unseen_or_assign_classes", crate::memory_census::freed_by(|| drop(unseen_or_assign_classes))),
            ("test_call_arities", crate::memory_census::freed_by(|| drop(test_call_arities))),
            ("declared_signatures", crate::memory_census::freed_by(|| drop(declared_signatures))),
            ("adapter", crate::memory_census::freed_by(|| drop(adapter))),
            ("concern_folded", crate::memory_census::freed_by(|| drop(concern_folded))),
            ("host_folded", crate::memory_census::freed_by(|| drop(host_folded))),
            ("inquirers", crate::memory_census::freed_by(|| drop(inquirers))),
            ("i18n", crate::memory_census::freed_by(|| drop(i18n))),
            ("helper_modules", crate::memory_census::freed_by(|| drop(helper_modules))),
            ("helper_index", crate::memory_census::freed_by(|| drop(helper_index))),
            ("open_classes", crate::memory_census::freed_by(|| drop(open_classes))),
            ("refined_action_bindings", crate::memory_census::freed_by(|| drop(refined_action_bindings))),
            ("action_names", crate::memory_census::freed_by(|| drop(action_names))),
            ("const_resolver", crate::memory_census::freed_by(|| drop(const_resolver))),
            ("source_indexed", crate::memory_census::freed_by(|| drop(source_indexed))),
            ("typed_constants", crate::memory_census::freed_by(|| drop(typed_constants))),
            ("data_factories", crate::memory_census::freed_by(|| drop(data_factories))),
            ("class_factories", crate::memory_census::freed_by(|| drop(class_factories))),
            ("constant_predicates", crate::memory_census::freed_by(|| drop(constant_predicates))),
            ("data_factories_without_custom_initialize", crate::memory_census::freed_by(|| drop(data_factories_without_custom_initialize))),
            ("strict_descendants_index", crate::memory_census::freed_by(|| drop(strict_descendants_index))),
            ("view_seeds", crate::memory_census::freed_by(|| drop(view_seeds))),
            ("callers_by_target", crate::memory_census::freed_by(|| drop(callers_by_target))),
            ("controller_action_meta_cache", crate::memory_census::freed_by(|| drop(controller_action_meta_cache))),
            ("fixpoint_rounds", crate::memory_census::freed_by(|| drop(fixpoint_rounds))),
            ("fixpoint_checks", crate::memory_census::freed_by(|| drop(fixpoint_checks))),
            ("settle", crate::memory_census::freed_by(|| drop(settle))),
            ("written_ivars", crate::memory_census::freed_by(|| drop(written_ivars))),
            ("session_key_types", crate::memory_census::freed_by(|| drop(session_key_types))),
            ("class_ivar_writes", crate::memory_census::freed_by(|| drop(class_ivar_writes))),
            ("site_cache", crate::memory_census::freed_by(|| drop(site_cache))),
            ("retyped_since_unify", crate::memory_census::freed_by(|| drop(retyped_since_unify))),
            ("settled_constants", crate::memory_census::freed_by(|| drop(settled_constants))),
            ("surveys", crate::memory_census::freed_by(|| drop(surveys))),
            ("retyped_since_survey", crate::memory_census::freed_by(|| drop(retyped_since_survey))),
            ("unify_memo", crate::memory_census::freed_by(|| drop(unify_memo))),
            ("predicate_bodies", crate::memory_census::freed_by(|| drop(predicate_bodies))),
            ("relation_params", crate::memory_census::freed_by(|| drop(relation_params))),
            ("class_object_params", crate::memory_census::freed_by(|| drop(class_object_params))),
            ("class_object_readers", crate::memory_census::freed_by(|| drop(class_object_readers))),
            ("sole_includers", crate::memory_census::freed_by(|| drop(sole_includers))),
            ("pagy_wrappers", crate::memory_census::freed_by(|| drop(pagy_wrappers))),
        ];
        let total: i64 = freed.iter().map(|(_, bytes)| bytes).sum();
        freed.sort_by_key(|(name, bytes)| (-bytes, *name));
        for (name, bytes) in freed.iter().filter(|(_, bytes)| *bytes >= 1_000_000) {
            crate::memory_census::note("analyzer", format_args!("field {name}: {:.1}MB", *bytes as f64 / 1e6));
        }
        crate::memory_census::note("analyzer", format_args!("total {:.1}MB", total as f64 / 1e6));
        classes
    }
}

#[cfg(test)]
mod site_cache_tests {
    use super::*;
    use std::path::PathBuf;

    fn analyzed(src: &str) -> (App, Analyzer) {
        let tree = [(PathBuf::from("app/lib/probe.rb"), src.as_bytes().to_vec())].into_iter().collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let mut analyzer = Analyzer::new(&app);
        analyzer.analyze(&mut app);
        (app, analyzer)
    }

    fn param(analyzer: &Analyzer, class: &str, method: &str) -> Option<Vec<Ty>> {
        analyzer
            .inferred_param_types(&ClassId(Symbol::from(class)), &Symbol::from(method))
            .map(<[Ty]>::to_vec)
    }

    // `Sink#take`'s argument is typed only once `Source.make` and then
    // `Relay.pass` have been harvested, a round apart. Relay's body is
    // retyped only in the round its callee moved; the sites of the
    // classes left alone are the ones the round before collected.
    const CHAIN: &str = "class Source\n  def self.make\n    41 + 1\n  end\nend\n\nclass Relay\n  def self.pass\n    Source.make\n  end\nend\n\nclass Caller\n  def self.run\n    Sink.new.take(Relay.pass)\n  end\nend\n\nclass Quiet\n  def self.run\n    Sink.new.take(\"s\")\n  end\nend\n\nclass Sink\n  def take(x)\n    x\n  end\nend\n";

    #[test]
    fn a_site_reached_rounds_later_types_its_parameter() {
        let (_, analyzer) = analyzed(CHAIN);
        let row = param(&analyzer, "Sink", "take").expect("Sink#take has a row");
        let arms = match &row[0] {
            Ty::Union { variants } => variants.iter().cloned().collect::<Vec<_>>(),
            other => vec![other.clone()],
        };
        assert!(arms.contains(&Ty::Int) && arms.contains(&Ty::Str), "{row:?}");
    }

    // Past the first round's full retype, and with enough classes left alone
    // that the frontier stays narrow, `Link0.get` reaches `Link5.get` a round
    // per link.
    fn analyzed_with_chain(files: &[(&str, &str)]) -> Analyzer {
        let mut tree: std::collections::BTreeMap<PathBuf, Vec<u8>> = std::collections::BTreeMap::new();
        for i in 0..6 {
            let body = if i == 0 { "41 + 1".to_string() } else { format!("Link{}.get", i - 1) };
            tree.insert(PathBuf::from(format!("lib/link{i}.rb")), format!("class Link{i}\n  def self.get\n    {body}\n  end\nend\n").into_bytes());
        }
        for i in 0..40 {
            tree.insert(PathBuf::from(format!("lib/idle{i}.rb")), format!("class Idle{i}\n  def a\n    1\n  end\nend\n").into_bytes());
        }
        tree.insert(PathBuf::from("lib/sink.rb"), b"class Sink\n  def take(x)\n    x\n  end\nend\n".to_vec());
        for (path, src) in files {
            tree.insert(PathBuf::from(path), src.as_bytes().to_vec());
        }
        let mut app = crate::ingest::ingest_app_from_tree(tree.into_iter().collect()).expect("ingest");
        let mut analyzer = Analyzer::new(&app);
        analyzer.analyze(&mut app);
        analyzer
    }

    // Only the `.with` caller is on the frontier when `Link5.get` moves: the
    // mailer is retyped because its `params` row moved. The debug build's
    // walk of every kept entry is the check.
    #[test]
    fn a_mailer_retyped_for_its_params_gives_new_sites() {
        let analyzer = analyzed_with_chain(&[
            ("app/models/trigger.rb", "class Trigger < ActiveRecord::Base\n  def run\n    ProbeMailer.with(value: Link5.get).ping\n  end\nend\n"),
            ("app/mailers/probe_mailer.rb", "class ProbeMailer < ActionMailer::Base\n  def ping\n    Sink.new.take(params[:value])\n    mail(to: 'x@y')\n  end\nend\n"),
        ]);
        let row = param(&analyzer, "Sink", "take").expect("Sink#take has a row");
        assert!(format!("{row:?}").contains("Int"), "{row:?}");
    }

    // The configuration pass types these bodies whatever the frontier, so it
    // has to say so itself; a controller with no such body stays reusable.
    #[test]
    fn the_configuration_pass_records_the_controllers_it_retypes() {
        let tree = [
            ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
            ("app/controllers/concerns/prefs.rb", "module Prefs\n  extend ActiveSupport::Concern\n\n  included do\n    class_attribute :_defs, default: []\n  end\n\n  class_methods do\n    def add_def(x)\n      self._defs = x\n    end\n  end\nend\n"),
            ("app/controllers/macro_controller.rb", "class MacroController < ApplicationController\n  include Prefs\n  add_def 1\nend\n"),
            ("app/controllers/plain_controller.rb", "class PlainController < ApplicationController\n  def show\n    head :ok\n  end\nend\n"),
        ]
        .into_iter()
        .map(|(path, src)| (PathBuf::from(path), src.as_bytes().to_vec()))
        .collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let mut analyzer = Analyzer::new(&app);
        analyzer.analyze(&mut app);
        analyzer.retyped_since_unify = Some(Default::default());
        analyzer.retyped_since_survey = Some(Default::default());
        analyzer.analyze_class_configuration(&mut app.controllers);
        let expected: crate::det::HashSet<ClassId> = [ClassId(Symbol::from("MacroController"))].into_iter().collect();
        assert_eq!(analyzer.retyped_since_unify.as_ref(), Some(&expected));
        assert_eq!(analyzer.retyped_since_survey.as_ref(), Some(&expected));
    }

    #[test]
    fn called_targets_skips_self_unknown_and_repeats() {
        let site = |class: &str, method: &str| -> SendSite {
            (ClassId(Symbol::from(class)), Symbol::from(method), Vec::new(), SiteKeywords { group: false, positional: None, keys: Vec::new(), splat: None, anonymous_forward: false, forwarded: Vec::new(), loose: LooseArgs::default() }, SiteRecv::Instance, None)
        };
        let caller = ClassId(Symbol::from("A"));
        let sites = vec![site("A", "own"), site("B", "go"), site("B", "go"), site("C", "go"), (unknown_receiver(), Symbol::from("x"), Vec::new(), SiteKeywords { group: false, positional: None, keys: Vec::new(), splat: None, anonymous_forward: false, forwarded: Vec::new(), loose: LooseArgs::default() }, SiteRecv::Instance, None)];
        let targets = called_targets(&caller, &sites);
        assert_eq!(targets, [(ClassId(Symbol::from("B")), Symbol::from("go")), (ClassId(Symbol::from("C")), Symbol::from("go"))]);
    }
}


#[cfg(test)]
mod library_reads_tests {
    use super::*;
    use crate::lower::mailer_templates::{lookup_dirs, lookup_dirs_of, looking_up_mailers_with};
    use std::path::PathBuf;

    fn analyzed(files: &[(&str, String)]) -> App {
        let tree = files.iter().map(|(path, src)| (PathBuf::from(path), src.as_bytes().to_vec())).collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let mut analyzer = Analyzer::new(&app);
        analyzer.analyze(&mut app);
        app
    }

    fn stale(names: &[&str]) -> crate::det::HashSet<ClassId> {
        names.iter().map(|n| ClassId(Symbol::from(*n))).collect()
    }

    fn mailer(call: &str) -> String {
        format!("class ProbeMailer < ActionMailer::Base\n  def ping\n    {call}\n  end\nend\n")
    }

    // The mailer's `mail` gains a `template_name:` between two reads: the
    // rewritten class is read again, so it looks up.
    #[test]
    fn a_rewritten_mailer_is_read_again_for_its_template_options() {
        let before = analyzed(&[("app/mailers/probe_mailer.rb", mailer("mail(to: 'x@y')"))]);
        let after = analyzed(&[("app/mailers/probe_mailer.rb", mailer("mail(to: 'x@y', template_name: 'other')"))]);
        let mut kept = BodySurveys::default();
        kept.library_reads(&before, None);
        assert!(kept.template_opts(&before).is_empty());
        kept.library_reads(&after, Some(&stale(&["ProbeMailer"])));
        assert_eq!(kept.template_opts(&after), ["ProbeMailer"].into_iter().collect());
        let looking = looking_up_mailers_with(&after, &kept.template_opts(&after));
        assert!(looking.contains("ProbeMailer"), "{looking:?}");
        assert_eq!(lookup_dirs_of(&after, looking), lookup_dirs(&after));
    }

    // A class the stale set leaves out keeps what it was read to; in a
    // debug build the check of every kept read catches a wrong stale set.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "kept library setup reads of")]
    fn a_rewritten_class_left_out_of_the_stale_set_fails_the_check() {
        let before = analyzed(&[("app/mailers/probe_mailer.rb", mailer("mail(to: 'x@y')"))]);
        let after = analyzed(&[("app/mailers/probe_mailer.rb", mailer("mail(to: 'x@y', template_name: 'other')"))]);
        let mut kept = BodySurveys::default();
        kept.library_reads(&before, None);
        kept.library_reads(&after, Some(&stale(&[])));
    }

    // A module's ivar write is retyped between two reads: the rewritten
    // module's writes are read again; a reopened module is walked whole.
    #[test]
    fn a_rewritten_module_is_read_again_for_its_ivar_writes() {
        let files = |value: &str| {
            vec![
                ("lib/probe_tracking.rb", format!("module ProbeTracking\n  def track\n    @last = {value}\n  end\nend\n")),
                ("lib/shared_a.rb", "module Shared\n  def a\n    @a = 1\n  end\nend\n".to_string()),
                ("lib/shared_b.rb", "module Shared\n  def b\n    @b = 'x'\n  end\nend\n".to_string()),
            ]
        };
        let before = analyzed(&files("1"));
        let after = analyzed(&files("'one'"));
        assert_ne!(module_ivars(&before), module_ivars(&after));
        let mut kept = BodySurveys::default();
        kept.library_reads(&before, None);
        assert_eq!(kept.module_ivars(&before), module_ivars(&before));
        kept.library_reads(&after, Some(&stale(&["ProbeTracking"])));
        assert_eq!(kept.module_ivars(&after), module_ivars(&after));
        let shared = &module_ivars(&after)[&ClassId(Symbol::from("Shared"))].0;
        assert_eq!(shared.len(), 2, "{shared:?}");
    }
}

/// The slots the signatures leave `untyped` on the Ruby family: a parameter a method nothing in the app calls passes on
/// as it came (`GadgetMaker.build(value)` handing `value` to `Gadget.new`), followed down further forwards, and the
/// reader of an ivar such a parameter is assigned to. The join dropped that pending argument beside the typed callers,
/// so the analysis keeps their type; only the sidecar, which Spinel trusts, stops claiming it. `returns` are the methods
/// already known to answer more than the analysis kept; the ones that answer their calls join them.
fn forwarded_from_uncalled(app: &App, marked: BTreeSet<(ParamKey, Option<usize>)>, returns: BTreeSet<(ParamKey, Option<usize>)>, sidecar: bool) -> BTreeSet<(ParamKey, Option<usize>)> {
    use crate::dialect::{MethodDef, MethodReceiver};
    let sent = sent_calls(app);
    let mut defs: Vec<(&ClassId, &MethodDef)> = Vec::new();
    for lc in &app.library_classes {
        defs.extend(lc.methods().map(|m| (&lc.name, m)));
    }
    for model in &app.models {
        defs.extend(model.methods().map(|m| (&model.name, m)));
    }
    let find = |key: &ParamKey| defs.iter().find(|(o, m)| **o == key.0 && m.name == key.1 && m.receiver == key.2).map(|(_, m)| *m);
    // The parameter a positional argument binds: the n-th positional one, or the `*rest` it reaches.
    let slot_of = |m: &MethodDef, pos: usize| {
        let mut n = 0;
        for (i, p) in m.params.iter().enumerate() {
            if p.keyword || p.forwarding {
                continue;
            }
            if p.rest || n == pos {
                return Some(i);
            }
            n += 1;
        }
        None
    };
    let mut out = marked;
    let resolver = std::cell::LazyCell::new(|| resolver(app, &defs));
    let resolve = |class: ClassId, method: &Symbol, side: MethodReceiver| (*resolver)(class, method, side);
    let date_times = DateTimes::of(&defs, &resolve);
    out.extend(date_times.methods.iter().map(|key| (key.clone(), None)));
    loop {
        let before = out.len();
        for (owner, m) in &defs {
            let own_key: ParamKey = ((*owner).clone(), m.name.clone(), m.receiver);
            let uncalled = !is_called(&sent, owner, m);
            let mut found: Vec<(ParamKey, Option<usize>)> = Vec::new();
            let mut check = |e: &Expr| {
                if let ExprNode::Send { recv, method, args, .. } = &*e.node {
                    let callee: Option<ParamKey> = match recv.as_ref().map(|r| (&*r.node, r.ty.as_ref())) {
                        None | Some((ExprNode::SelfRef, _)) => Some(((*owner).clone(), method.clone(), m.receiver)),
                        Some((ExprNode::Const { path }, _)) => {
                            let id = ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")));
                            Some(if method.as_str() == "new" { (id, Symbol::from("initialize"), MethodReceiver::Instance) } else { (id, method.clone(), MethodReceiver::Class) })
                        }
                        Some((_, Some(Ty::Class { id, .. }))) => Some((id.clone(), method.clone(), MethodReceiver::Instance)),
                        _ => None,
                    };
                    if let Some(callee) = callee.filter(|c| *c != own_key) {
                        for (pos, a) in args.iter().enumerate() {
                            if matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::Hash { kwargs: true, .. } | ExprNode::KeywordSplat { .. }) {
                                break;
                            }
                            let param = match &*a.node {
                                ExprNode::Var { name, .. } => m.params.iter().position(|p| p.name == *name && !p.keyword),
                                _ => None,
                            };
                            let open = date_times.named && date_times.holds(a, owner, m, &mut Vec::new(), &resolve) || match param {
                                Some(j) => {
                                    (uncalled && a.ty.as_ref().is_none_or(|t| matches!(t, Ty::Var { .. })))
                                        || out.contains(&(own_key.clone(), Some(j)))
                                }
                                // A value typed nowhere, whoever calls the method: a block's parameter (`names.each { |name| add(name) }`).
                                None => matches!(a.ty, Some(Ty::Var { .. })) || sidecar && open_number(a, m, &|i| out.contains(&(own_key.clone(), Some(i))), &mut Vec::new()),
                            };
                            if let Some(i) = open.then(|| find(&callee).and_then(|d| slot_of(d, pos))).flatten() {
                                found.push((callee.clone(), Some(i)));
                            }
                        }
                    }
                }
            };
            visit_exprs(&m.body, &mut check);
            out.extend(found);
        }
        if out.len() == before {
            break;
        }
    }
    // The ivar a marked parameter is assigned to as it came, and the reader that answers it.
    let mut ivars: BTreeSet<(ClassId, Symbol)> = BTreeSet::new();
    for ((owner, name, side), slot) in out.clone() {
        let (Some(i), Some(m)) = (slot, find(&(owner.clone(), name, side))) else { continue };
        // Not indexed: two `def`s of one key can differ, and the slot be the other's.
        let Some(param) = m.params.get(i).map(|p| p.name.clone()) else { continue };
        visit_exprs(&m.body, &mut |e| {
            if let ExprNode::Assign { target: crate::expr::LValue::Ivar { name }, value } = &*e.node
                && matches!(&*value.node, ExprNode::Var { name: v, .. } if *v == param)
            {
                ivars.insert((owner.clone(), name.clone()));
            }
        });
    }
    if sidecar {
        for (owner, m) in &defs {
            let own_key: ParamKey = ((*owner).clone(), m.name.clone(), m.receiver);
            let marked: Vec<bool> = (0..m.params.len()).map(|i| out.contains(&(own_key.clone(), Some(i)))).collect();
            let open_param = |i: usize| marked[i];
            visit_exprs(&m.body, &mut |e| {
                if m.receiver == MethodReceiver::Instance
                    && let ExprNode::Assign { target: LValue::Ivar { name }, value } = &*e.node
                    && value_leaves(value, false).into_iter().any(|v| open_number(v, m, &open_param, &mut Vec::new()))
                {
                    ivars.insert(((*owner).clone(), name.clone()));
                }
            });
            if return_leaves(&m.body).into_iter().any(|leaf| open_number(leaf, m, &open_param, &mut Vec::new())) {
                out.insert((own_key, None));
            }
        }
    }
    for (owner, m) in &defs {
        if m.receiver == MethodReceiver::Instance
            && m.params.is_empty()
            && matches!(&*m.body.node, ExprNode::Ivar { name } if ivars.contains(&((*owner).clone(), name.clone())))
        {
            out.insert((((*owner).clone(), m.name.clone(), m.receiver), None));
        }
    }
    out.extend(returns);
    // A method answering such a method's call as its own (`def self.current_tenant = instance.current_tenant`), on any path.
    if out.iter().all(|(_, slot)| slot.is_some()) {
        return out;
    }
    loop {
        let before = out.len();
        for (owner, m) in &defs {
            let key = (((*owner).clone(), m.name.clone(), m.receiver), None);
            if !out.contains(&key) && return_leaves(&m.body).into_iter().any(|leaf| answers_open_call(leaf, owner, m, &|class, method, side| resolve(class, method, side).is_some_and(|key| out.contains(&(key, None))), sidecar.then_some(&ivars), &mut Vec::new())) {
                out.insert(key);
            }
        }
        if out.len() == before {
            break;
        }
    }
    out
}

fn resolver<'a>(app: &'a App, defs: &[(&'a ClassId, &'a crate::dialect::MethodDef)]) -> impl Fn(ClassId, &Symbol, crate::dialect::MethodReceiver) -> Option<ParamKey> + use<'a> {
    let parents: HashMap<&ClassId, &ClassId> = app.library_classes.iter().filter_map(|lc| Some((&lc.name, lc.parent.as_ref()?))).collect();
    let own: crate::det::HashSet<ParamKey> = defs.iter().map(|(owner, m)| ((*owner).clone(), m.name.clone(), m.receiver)).collect();
    move |class, method, side| {
        let mut key = (class, method.clone(), side);
        // Bounded: a reopened class can name itself as its parent.
        for _ in 0..32 {
            if own.contains(&key) {
                break;
            }
            key.0 = (*parents.get(&key.0)?).clone();
        }
        Some(key)
    }
}

fn called_method(recv: Option<&Expr>, method: &Symbol, owner: &ClassId, m: &crate::dialect::MethodDef) -> Option<ParamKey> {
    use crate::dialect::MethodReceiver;
    match recv.map(|r| (&*r.node, r.ty.as_ref())) {
        None | Some((ExprNode::SelfRef, _)) => Some((owner.clone(), method.clone(), m.receiver)),
        Some((ExprNode::Const { path }, _)) => {
            let id = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
            Some((ClassId(Symbol::from(id)), method.clone(), MethodReceiver::Class))
        }
        Some((_, Some(ty))) => match ty.peel_nilable() {
            Ty::Class { id, .. } => Some((id.clone(), method.clone(), MethodReceiver::Instance)),
            _ => None,
        },
        _ => None,
    }
}

/// Not declared as their `Ty::Time`: analysis folds a `DateTime` into it, and Ruby's is a `Date`, no `Time`.
#[derive(Default)]
struct DateTimes {
    named: bool,
    methods: BTreeSet<ParamKey>,
    ivars: BTreeSet<(ClassId, Symbol)>,
}

impl DateTimes {
    fn of(defs: &[(&ClassId, &crate::dialect::MethodDef)], resolve: &dyn Fn(ClassId, &Symbol, crate::dialect::MethodReceiver) -> Option<ParamKey>) -> DateTimes {
        let mut found = DateTimes::default();
        for (_, m) in defs {
            visit_exprs(&m.body, &mut |e| found.named |= Self::built(e));
        }
        if !found.named {
            return found;
        }
        loop {
            let before = (found.methods.len(), found.ivars.len());
            for (owner, m) in defs {
                let mut written = Vec::new();
                visit_exprs(&m.body, &mut |e| {
                    if let ExprNode::Assign { target: LValue::Ivar { name }, value } | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } = &*e.node
                        && found.holds(value, owner, m, &mut Vec::new(), resolve)
                    {
                        written.push(((*owner).clone(), name.clone()));
                    }
                });
                found.ivars.extend(written);
                if return_leaves(&m.body).into_iter().any(|leaf| found.holds(leaf, owner, m, &mut Vec::new(), resolve)) {
                    found.methods.insert(((*owner).clone(), m.name.clone(), m.receiver));
                }
            }
            if (found.methods.len(), found.ivars.len()) == before {
                return found;
            }
        }
    }

    fn built(e: &Expr) -> bool {
        let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node else { return false };
        if method.as_str() == "to_datetime" {
            return true;
        }
        matches!(&*recv.node, ExprNode::Const { path } if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["DateTime"]))
            && matches!(e.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Time))
    }

    fn holds(
        &self,
        e: &Expr,
        owner: &ClassId,
        m: &crate::dialect::MethodDef,
        read: &mut Vec<Symbol>,
        resolve: &dyn Fn(ClassId, &Symbol, crate::dialect::MethodReceiver) -> Option<ParamKey>,
    ) -> bool {
        if Self::built(e) {
            return true;
        }
        match &*e.node {
            ExprNode::Ivar { name } => self.ivars.contains(&(owner.clone(), name.clone())),
            ExprNode::Assign { value, .. } | ExprNode::OpAssign { value, .. } => self.holds(value, owner, m, read, resolve),
            ExprNode::BoolOp { left, right, .. } => [left, right].into_iter().any(|side| self.holds(side, owner, m, read, resolve)),
            ExprNode::If { .. } | ExprNode::Case { .. } | ExprNode::Seq { .. } | ExprNode::BeginRescue { .. } => {
                value_leaves(e, false).into_iter().any(|leaf| !std::ptr::eq(leaf, e) && self.holds(leaf, owner, m, read, resolve))
            }
            ExprNode::Var { name, .. } if !read.contains(name) => {
                read.push(name.clone());
                let mut written = Vec::new();
                local_writes(&m.body, name, &mut written);
                written.into_iter().any(|v| self.holds(v, owner, m, read, resolve))
            }
            ExprNode::Send { recv, method, .. } => {
                called_method(recv.as_ref(), method, owner, m)
                    .and_then(|(class, method, side)| resolve(class, &method, side))
                    .is_some_and(|key| self.methods.contains(&key))
                    // Not every method that answers `Ty::Time`: these make a Time of it (activesupport's `DateTime#utc` too).
                    || matches!(e.ty, Some(Ty::Time))
                        && !matches!(method.as_str(), "to_time" | "utc" | "getutc" | "gmtime" | "localtime" | "getlocal" | "in_time_zone")
                        && recv.as_ref().is_some_and(|r| self.holds(r, owner, m, read, resolve))
            }
            _ => false,
        }
    }
}

/// Not the registry's nil: the join left out a value with no type (`@limit = ActiveSupport.cast_integer(value)`).
fn answers_written_ivar<'a>(method: &crate::dialect::MethodDef, methods: impl Iterator<Item = &'a crate::dialect::MethodDef>) -> bool {
    let read: Vec<&Symbol> = return_leaves(&method.body)
        .into_iter()
        .filter_map(|leaf| match &*leaf.node {
            ExprNode::Ivar { name } => Some(name),
            _ => None,
        })
        .collect();
    let mut written = false;
    for m in methods.filter(|m| !read.is_empty() && m.receiver == method.receiver) {
        visit_exprs(&m.body, &mut |e| match &*e.node {
            ExprNode::Assign { target: LValue::Ivar { name }, value } | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } => {
                written |= read.contains(&name) && value.ty != Some(Ty::Nil);
            }
            ExprNode::MultiAssign { targets, value } => {
                // Not a target past the last value: `@a, @b = 7` leaves `@b` nil.
                written |= targets.iter().enumerate().any(|(i, t)| {
                    matches!(t, LValue::Ivar { name } if read.contains(&name)) && crate::analyze::body::multiassign_target_ty(value, i) != Some(Ty::Nil)
                });
            }
            _ => {}
        });
    }
    written
}

fn number_operands(value: &Expr) -> Option<[&Expr; 2]> {
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*value.node else { return None };
    let [other] = args.as_slice() else { return None };
    (matches!(method.as_str(), "+" | "-" | "*" | "/" | "%" | "**") && matches!(value.ty, Some(Ty::Int | Ty::Float))).then_some([recv, other])
}

/// A number typed Integer or Float only because the analysis guesses the other operand is no wider: `400 * rate` is a
/// Float where an untyped `rate` is one.
fn open_number(value: &Expr, m: &crate::dialect::MethodDef, open_param: &dyn Fn(usize) -> bool, read: &mut Vec<Symbol>) -> bool {
    if let Some([recv, other]) = number_operands(value) {
        return other.ty.as_ref().is_none_or(Ty::has_unknown_arm)
            || [recv, other].into_iter().any(|side| {
                matches!(&*side.node, ExprNode::Var { name, .. } if m.params.iter().position(|p| p.name == *name).is_some_and(open_param))
                    || open_number(side, m, open_param, read)
            });
    }
    match &*value.node {
        ExprNode::Var { name, .. } if !read.contains(name) => {
            read.push(name.clone());
            let mut written = Vec::new();
            local_writes(&m.body, name, &mut written);
            written.into_iter().any(|v| open_number(v, m, open_param, read))
        }
        _ => false,
    }
}

/// Whether `value`, in `m`'s body, can be what a method `open` answers for returns.
fn answers_open_call(
    value: &Expr,
    owner: &ClassId,
    m: &crate::dialect::MethodDef,
    open: &dyn Fn(ClassId, &Symbol, crate::dialect::MethodReceiver) -> bool,
    ivars: Option<&BTreeSet<(ClassId, Symbol)>>,
    read: &mut Vec<Symbol>,
) -> bool {
    if let Some(open_ivars) = ivars
        && let Some(sides) = number_operands(value)
        && sides.into_iter().any(|side| {
            matches!(&*side.node, ExprNode::Ivar { name } if m.receiver == crate::dialect::MethodReceiver::Instance && open_ivars.contains(&(owner.clone(), name.clone())))
                || answers_open_call(side, owner, m, open, ivars, read)
        })
    {
        return true;
    }
    let mut any = |values: Vec<&Expr>| values.into_iter().any(|v| answers_open_call(v, owner, m, open, ivars, read));
    match &*value.node {
        ExprNode::BoolOp { left, right, .. } => any([left, right].into_iter().flat_map(|side| value_leaves(side, false)).collect()),
        ExprNode::Assign { value, .. } | ExprNode::OpAssign { value, .. } => any(value_leaves(value, false)),
        ExprNode::Var { name, .. } if !read.contains(name) => {
            read.push(name.clone());
            let mut written = Vec::new();
            local_writes(&m.body, name, &mut written);
            written.into_iter().any(|v| answers_open_call(v, owner, m, open, ivars, read))
        }
        ExprNode::Send { recv, method, .. } => {
            use crate::dialect::MethodReceiver;
            match recv.as_ref().map(|r| (&*r.node, r.ty.as_ref())) {
                None | Some((ExprNode::SelfRef, _)) => open(owner.clone(), method, m.receiver),
                Some((ExprNode::Const { path }, _)) => {
                    open(ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"))), method, MethodReceiver::Class)
                }
                Some((_, Some(ty))) => match ty.peel_nilable() {
                    Ty::Class { id, .. } => open(id.clone(), method, MethodReceiver::Instance),
                    _ => false,
                },
                _ => false,
            }
        }
        _ => false,
    }
}

/// What a body assigns to the local `name`.
fn local_writes<'a>(body: &'a Expr, name: &Symbol, out: &mut Vec<&'a Expr>) {
    if let ExprNode::Assign { target: LValue::Var { name: target, .. }, value } | ExprNode::OpAssign { target: LValue::Var { name: target, .. }, value, .. } = &*body.node
        && target == name
    {
        out.extend(value_leaves(value, false));
    }
    body.node.for_each_child(&mut |c| local_writes(c, name, out));
}

fn visit_exprs(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    e.node.for_each_child(&mut |c| visit_exprs(c, f));
}

fn is_called(sent: &crate::det::HashSet<(Option<Symbol>, Symbol)>, owner: &ClassId, m: &crate::dialect::MethodDef) -> bool {
    // Not judged by its own name: `initialize` runs from `new`, and a writer from dynamic assignment (`send("#{k}=")`).
    if m.name.as_str() == "initialize" || m.name.as_str().ends_with('=') || m.kind != crate::dialect::AccessorKind::Method {
        return true;
    }
    let short = Symbol::from(owner.0.as_str().rsplit("::").next().unwrap_or(owner.0.as_str()));
    sent.contains(&(None, m.name.clone()))
        || match m.receiver {
            MethodReceiver::Class => sent.contains(&(Some(short), m.name.clone())),
            MethodReceiver::Instance => sent.contains(&(Some(Symbol::from("")), m.name.clone())),
        }
}

/// Every call in the app, keyed by its receiver: `None` for none, the last segment of a
/// constant one, `""` for any other; and every Symbol literal (`send(:build, …)`) as a receiverless call by that name.
fn sent_calls(app: &App) -> crate::det::HashSet<(Option<Symbol>, Symbol)> {
    fn walk(e: &crate::expr::Expr, out: &mut crate::det::HashSet<(Option<Symbol>, Symbol)>) {
        match &*e.node {
            ExprNode::Send { recv, method, .. } => {
                let key = recv.as_ref().map(|r| match &*r.node {
                    ExprNode::Const { path } => path.last().cloned().unwrap_or_else(|| Symbol::from("")),
                    _ => Symbol::from(""),
                });
                out.insert((key, method.clone()));
            }
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => {
                out.insert((None, value.clone()));
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = crate::det::HashSet::default();
    crate::lower::for_each_hook_body_ref(app, &mut |body| walk(body, &mut out));
    for view in &app.views {
        walk(&view.body, &mut out);
    }
    for tm in &app.test_modules {
        tm.setup.iter().for_each(|s| walk(s, &mut out));
        tm.tests.iter().for_each(|t| walk(&t.body, &mut out));
        tm.helpers.iter().for_each(|h| walk(&h.body, &mut out));
    }
    for program in &app.file_programs {
        for item in &program.items {
            if let crate::app::ProgramItem::Statement(stmt) = item {
                walk(stmt, &mut out);
            }
        }
    }
    for stmt in &app.boot_program {
        walk(stmt, &mut out);
    }
    out
}

/// A module Rails itself includes in `ActiveRecord::Base`, so a model that includes it again gains nothing.
fn in_every_record(module: &str) -> bool {
    module == "ActiveRecord::TokenFor"
}
