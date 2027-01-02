//! The whole-program IR root: a Rails application as one data
//! structure. Ingest produces an `App`, analyze annotates it in place,
//! the post-analyze lowerings reshape it, and every emitter consumes
//! it — this struct is the deliverable each stage hands the next. It
//! is serde-serializable end to end because tests, the wasm build, and
//! the IR dump round-trip it as JSON (`schema_version` names the
//! shape), so a field that can't serialize can't join the IR. Beyond
//! the core sections (schema, models, controllers, routes, views),
//! the trailing maps persist facts analyze already computed — partial
//! local types, view ivar contexts, render edges — so lowerers and
//! IDE consumers read them instead of re-deriving.

use std::collections::{BTreeMap, BTreeSet};
use crate::det::HashMap;

use serde::{Deserialize, Serialize};

use crate::dialect::{
    Controller, Filter, Fixture, LibraryClass, MethodDef, Model, ModelBodyItem, RouteTable,
    TestModule, View,
};
use crate::expr::Expr;
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::schema::Schema;
use crate::ty::Ty;

/// A condition on the including class, read from a concern's
/// `included do`: `self == A` / `self != A` / `in?([A, B])`, under `if`
/// or `unless`. `classes` are the constants as written. `asked` is instead
/// a module's predicate of the includer, `Devise::Orm.active_record?(self)`:
/// the module and the method, which a gem hook answers per includer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IncluderGuard {
    pub classes: Vec<String>,
    pub negate: bool,
    #[serde(default)]
    pub asked: Option<(String, String)>,
}

impl IncluderGuard {
    /// Whether the guard holds for the includer named `includer` (its
    /// full name). A root-qualified constant (`::Account`) names exactly
    /// one class and matches only that full name. An unqualified one
    /// matches the full name or its trailing segments (`Account` admits
    /// `Billing::Account` only when written in that namespace; the ingest
    /// sees the bare name, so a suffix match on `::` boundaries is what
    /// it can do).
    pub fn admits(&self, includer: &str) -> bool {
        let hit = self.classes.iter().any(|c| match c.strip_prefix("::") {
            Some(rooted) => includer == rooted,
            None => includer == c || includer.ends_with(&format!("::{c}")),
        });
        hit != self.negate
    }
}

/// A stretch of a Concern's `included do` block, and the `include` that ran
/// it on the class (synthetic when no statement of the class did).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct IncludedBlock {
    pub part: Span,
    pub at: Span,
}

/// One item of [`App::concern_guarded_items`]: the guard, the item, and
/// `at`, the number of the module's unconditional items
/// (`concern_model_items`) declared before it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConcernGuardedItem {
    pub guard: IncluderGuard,
    pub item: ModelBodyItem,
    pub at: usize,
}

/// The generated module whose `run(server)` performs the app's
/// `after_initialize` callbacks (`ingest::after_initialize`); each entry
/// calls it once the database and the job drain are set up, saying whether
/// it serves (`project::apply_app_initializers`).
pub const AFTER_INITIALIZE_RUNNER: &str = "AppInitializers";

/// The top-level IR: a Rails application as data. This is the serializable
/// deliverable — the thing ingesters produce and emitters consume.

/// A `validates` call kept for its custom keys (`ingest::each_validator`):
/// the model, the call's span and source text, each key with the app
/// `EachValidator` class it names, and the call's built-in rules.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EachValidatorCall {
    pub model: ClassId,
    pub span: Span,
    pub text: String,
    pub keys: Vec<(String, String)>,
    /// The call's lowered built-in rules, by key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<String>,
}

/// Original unspecialized body of a class-method `Class.new(self)` factory or
/// specialized base instance method, saved during `ingest::class_new_factory`
/// and restored on dynamic targets (Ruby/JRuby) during post-analyze lowering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClassMethodFactoryFallback {
    pub base: ClassId,
    pub method: Symbol,
    pub receiver: crate::dialect::MethodReceiver,
    #[serde(default, skip_serializing_if = "crate::span::Span::is_synthetic")]
    pub name_span: crate::span::Span,
    pub original_body: crate::expr::Expr,
}

/// A constant defined by a file `roundhouse.yml`'s `exclude` leaves out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedConstant {
    /// Its full name.
    pub name: String,
    /// The file, relative to the app, and the pattern that covers it.
    pub path: String,
    pub pattern: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Untyped {
    Whole,
    Elements,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct App {
    pub schema_version: u32,
    pub schema: Schema,
    /// `db/migrate/*.rb` in version order, each with the schema changes it
    /// makes, read whatever the schema source is (schema.rb stays
    /// canonical for the schema itself): what an emitted app's `db:migrate`
    /// applies to a database an earlier build created.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrations: Vec<crate::schema::Migration>,
    pub models: Vec<Model>,
    /// Non-model classes living under `app/models/` (e.g. specialized
    /// has_many proxies). Classified at ingest time by superclass:
    /// extends ApplicationRecord/ActiveRecord::Base → `models`;
    /// otherwise → here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library_classes: Vec<LibraryClass>,
    /// A parameter some caller passes a value the analysis could not
    /// type stays `untyped` instead of taking the other callers' type
    /// (#617). Set for the Ruby family: Spinel trusts the RBS it ships.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pins_unresolved_params: bool,
    /// Parameters by name, and returns (`None`). Not in the signatures, which the lowerings read: for the `.rbs` alone (#1652).
    #[serde(skip)]
    pub sidecar_untyped: BTreeMap<(ClassId, Symbol, crate::dialect::MethodReceiver, Option<Symbol>), Untyped>,
    /// `lower::ractor_shareable` rewrote `Ractor.make_shareable` and
    /// `&Ractor.shareable_proc` for a target without `Ractor`, so the
    /// analysis reports one it missed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ractor_lowered: bool,
    /// Framework calls still use their lowered ABI; native argument
    /// preservation requires a source library declaration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_library_keywords: bool,
    /// A row a `select` narrowed notes the columns it left out (`_note_unloaded`); the strict targets load every column.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial_rows: bool,
    /// `Data.define` subclass `initialize` `super(..., **rest)` rejects unknown
    /// keywords at runtime (Ruby/JRuby). False on Spinel until Spinel enforces
    /// unknown keywords through `super` into `Data#initialize`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_data_super_keywords: bool,
    /// True when the target natively supports runtime `Object#extend` on any
    /// live object (CRuby / JRuby), so `lower::object_extend` leaves instance
    /// `extend` calls in place instead of replacing them with raise stubs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_object_extend: bool,
    /// Each gem-source file whose top level runs more than declarations
    /// when Ruby loads it (`ingest::library_class::file_program`): its
    /// declarations, statements and requires, in source order. The Ruby
    /// family emits each as one file (`app/models/roundhouse_files/…`),
    /// loaded where a carried file requires it, else at boot when
    /// Bundler requires its gem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_programs: Vec<FileProgram>,
    /// The gem-source files the boot loads, in load order: a literal
    /// `require` in config/boot.rb, application.rb or environment.rb,
    /// and `Bundler.require`'s entry file of each PATH or source gem
    /// (`lib/<name>.rb`, or what the Gemfile's `require:` names); then
    /// the gem files an app support file requires, as it loads at boot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot_gem_entries: Vec<String>,
    pub controllers: Vec<Controller>,
    pub routes: RouteTable,
    pub views: Vec<View>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_modules: Vec<TestModule>,
    /// Runtime-provided test helper modules mixed into a reopened Rails test
    /// base in `test/test_helper.rb` (e.g. `Devise::Test::IntegrationHelpers`,
    /// `Warden::Test::Helpers`), emitted as `(base_class, module_name)` pairs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_base_runtime_includes: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<Fixture>,
    /// Body of `db/seeds.rb` as a typed expression (usually a
    /// `Seq` of AR-create calls with an early-return guard). The
    /// TS emitter wraps it in `async function run()` and the
    /// generated `main.ts` invokes it at startup when the DB is
    /// fresh. None when the app has no seeds file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeds: Option<Expr>,
    /// Where `db/seeds.rb` defines each helper `ingest::seed_helpers`
    /// lifted into the `Seeds` module: off the ruby family that module
    /// is refused here (`project::report_seed_helpers`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seed_helper_spans: Vec<crate::span::Span>,
    /// The app's own top-level initializer statements, in load order
    /// (`ingest::boot_program`): run at boot on the ruby family and spinel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot_program: Vec<Expr>,
    /// The statements of [`App::boot_program`] that a gem file runs as it
    /// loads (`ingest::gem_load_program`): the ruby family leaves them to
    /// the file's program, which runs them where the file is required.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gem_load_statements: Vec<crate::span::Span>,
    /// The gem files the boot loads, as `ingest::gem_load_program` walks them (normalized source paths).
    #[serde(default, skip_serializing_if = "crate::det::HashSet::is_empty")]
    pub gem_loaded_files: crate::det::HashSet<String>,
    /// The constants an initializer statement held by a gem not compiled
    /// from source calls (`Rack::Attack` of `Rack::Attack.throttle`):
    /// `ingest::auto_source_gems` brings that gem in, and the statement
    /// then joins [`App::boot_program`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot_gem_constants: Vec<String>,
    /// The Rack middleware a source gem's Railtie `use`s, outermost
    /// first (`ingest::railtie_middleware`): both ruby-family boots stack
    /// them in front of the routes, where Rails puts them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gem_middlewares: Vec<String>,
    /// The block a `use` passes its middleware (`use Warden::Manager do |config| … end`), by class,
    /// as brace-block Ruby the stack hands the constructor.
    #[serde(default, skip_serializing_if = "crate::det::HashMap::is_empty")]
    pub gem_middleware_blocks: crate::det::HashMap<String, String>,
    /// The arguments a `use` passes its middleware after the app it wraps, by class, as Ruby source
    /// (`*Devise.omniauth_configs[:github].args` for a provider Devise's loop unrolled to).
    #[serde(default, skip_serializing_if = "crate::det::HashMap::is_empty")]
    pub gem_middleware_args: crate::det::HashMap<String, String>,
    /// The Rack env keys a stacked middleware writes, and the class there (`"warden"` → `Warden::Proxy`).
    #[serde(default, skip_serializing_if = "crate::det::HashMap::is_empty")]
    pub rack_env_writes: crate::det::HashMap<String, String>,
    /// The Rack middleware `config/application.rb` inserts at position 0,
    /// outermost first (`ingest::railtie_middleware`): stacked in front of
    /// the static file server, RequestId and Runtime, where Rails puts them.
    /// Their blocks are in [`App::gem_middleware_blocks`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_outermost_middlewares: Vec<String>,
    /// `config.active_record.shard_resolver = <expr>` from `config/application.rb`,
    /// preserved as Ruby source for CRuby/JRuby request-level shard routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shard_resolver_source: Option<String>,
    /// `run Rack::URLMap.new(...)` from the source app's `config.ru`, preserved
    /// as Ruby source so CRuby/JRuby apps mounted under multiple prefixes (e.g.
    /// `/` and `/circles`) serve and test through the same URLMap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_ru_url_map: Option<String>,
    /// The insertions it could not read, reported by analyze.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gem_middleware_refusals: Vec<crate::diagnostic::Diagnostic>,
    /// Hard refusals for invalid `ActiveSupport.on_load(:turbo_streams_tag_builder)` blocks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turbo_streams_tag_builder_refusals: Vec<crate::diagnostic::Diagnostic>,
    /// Controller lookup prefixes attached to synthetic views created by `lower::view_calls`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub view_lookup_prefixes: HashMap<Symbol, Vec<String>>,
    /// The classes ActionMailer's `register_interceptor` and `register_observer` name (`ingest::mail_hooks`).
    #[serde(default, skip_serializing_if = "crate::ingest::mail_hooks::MailHooks::is_empty")]
    pub mail_hooks: crate::ingest::mail_hooks::MailHooks,
    /// A def hoisted out of a concern's `included do` that a module the same block includes also defines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub included_hoist_conflicts: Vec<crate::diagnostic::Diagnostic>,
    /// A superclass expression read off a configured object that did not fold to a constant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superclass_refusals: Vec<crate::diagnostic::Diagnostic>,
    /// A CurrentAttributes `attribute` option the lowering cannot reproduce (`ingest::current_attributes`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current_attribute_refusals: Vec<crate::diagnostic::Diagnostic>,
    /// Routes a gem's routing method draws that are left out (`ingest::gem_hooks::omits_on_failure`), at the call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gem_route_gaps: Vec<crate::diagnostic::Diagnostic>,
    /// What `config/sitemap.rb` asks of sitemap_generator that the compiled config does not carry (`ingest::sitemap_config`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sitemap_gaps: Vec<crate::diagnostic::Diagnostic>,
    /// Each `has_attached_file` whose reader `ingest::paperclip` wrote, as the error that says what it does not do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paperclip_attachments: Vec<crate::diagnostic::Diagnostic>,
    /// Some attachment's files are stored by the emitted app (`runtime/gems/paperclip/storing.rb`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paperclip_stores: bool,
    /// And some in an S3 bucket (`runtime/gems/paperclip/s3.rb`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paperclip_bucket: bool,
    /// Each such model's declarations and what was written for them, for a target that leaves them to a person (Roda).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paperclip_sources: Vec<(crate::ident::ClassId, Vec<crate::ingest::paperclip::Replaced>)>,
    /// `RouteHelpers` methods a gem's load generates from its route tables (Devise's `new_session_path(resource_or_scope)`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_route_helpers: Vec<crate::dialect::MethodDef>,
    /// The calls those helpers come from: a generated method's own span is not in the app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_route_helper_calls: Vec<crate::span::Span>,
    /// Pins from `config/importmap.rb`, expanded (each
    /// `pin_all_from` has been resolved into explicit per-file
    /// pins via `app/javascript/**` walking). Consumed by the
    /// `<%= javascript_importmap_tags %>` view-helper lowering.
    /// None when the app has no importmap.rb.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importmap: Option<Importmap>,
    /// An engine's own import map (`MissionControl::Jobs.importmap`), by
    /// the module it is drawn onto: `Importmap.pins_for_<module>` in the
    /// emitted tree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engine_importmaps: Vec<(String, Importmap)>,
    /// Kept apart from `importmap`, which an app without a `config/importmap.rb` has none of.
    #[serde(skip)]
    pub asset_tables: AssetTables,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inertia: Option<InertiaConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vite_manifest: Option<ViteManifest>,
    /// Logical stylesheet names discovered in `app/assets/stylesheets/`
    /// + `app/assets/builds/` (file stems without `.css`). When the
    /// ERB uses `stylesheet_link_tag :app, ...`, Rails with Propshaft
    /// + tailwindcss-rails expands to one `<link>` per stylesheet in
    /// these dirs; our emitter mirrors the expansion so the rendered
    /// head matches structurally.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stylesheets: Vec<String>,
    /// User-authored RBS sidecars discovered under `sig/**/*.rbs` in
    /// the Rails app root. Keyed by fully-qualified class/module name
    /// (nested namespaces joined with `::`), inner map is method name
    /// → signature (`Ty::Fn`). The analyzer consults these when
    /// building `ClassInfo` so user methods the Rails conventions
    /// can't fully type (helpers, concerns, POROs) still flow types.
    /// Empty when the app ships no `sig/` directory.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub rbs_signatures: HashMap<ClassId, HashMap<Symbol, Ty>>,
    /// Declared instance storage for supported generic classes.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub rbs_generic_ivars: crate::rbs::IvarTable,
    /// How the `sig/` sidecars and inline signatures behind
    /// `rbs_signatures` spelled each class name (`crate::rbs::Spellings`).
    /// Provenance only: the Ruby RBS writer reads it to keep a declared
    /// name as written when its lexical nesting is preserved; identity
    /// and every other reader use the ids.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub rbs_spellings: crate::rbs::MethodSpellings,
    /// Which of the methods `rbs_signatures` holds were declared as INSTANCE methods. That table keys a class's
    /// methods by name only, so a `def self.h` fills the same slot as a `def h`; this says which one the declaration
    /// was. A reader trusted for what a `sig/` says about it reads this first.
    /// Each is held with the source gem whose `sig/` declared it, `None` for the app's own: a gem speaks for the
    /// methods its own code defines, the app for any.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub rbs_instance_methods: HashMap<ClassId, BTreeMap<Symbol, Option<String>>>,
    /// What a `sig/**/*.rbs` sidecar says a class INCLUDES, keyed by
    /// the declaring class and holding the module names as written.
    ///
    /// Ancestry is the one fact about a gem's base class that the tree
    /// cannot see for itself, and guessing it from a method name is
    /// what `docs/guide/transpile.md` says not to do. A sidecar is
    /// where an app states it.
    pub rbs_includes: HashMap<ClassId, Vec<ClassId>>,
    /// The app's `Gemfile.lock`, parsed, when the tree carries one.
    /// Read at ingest for the gem census ([`crate::gems`]) and the
    /// unknown-gem attribution of diagnostics, and by the view lowering
    /// for the one gem that changes a framework helper's markup: `lexxy`
    /// replaces Action Text's `rich_text_area`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gem_lock: Option<crate::gems::Lockfile>,
    /// The Rails frameworks `config/application.rb` loads, as top-level
    /// constant names (`rails/all` → every framework; individual
    /// `require "active_storage/engine"` lines → just those). `None`
    /// when the file is absent or unreadable, which is also what a
    /// non-Rails tree looks like. Read by `lower::defined_const_fold`,
    /// which answers `defined?(ActiveStorage)` from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_frameworks: Option<Vec<String>>,
    /// The environments whose `config/environments/<env>.rb` sets
    /// `config.assume_ssl = true` (TLS ends at a proxy in front of the app).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assume_ssl_envs: Vec<String>,
    /// The classes and method headers the locked gems' Tapioca RBIs
    /// declare ([`crate::gem_boundary`]). Declarations only, read at
    /// ingest when the tree (or the real location of its lockfile) has
    /// `sorbet/rbi/gems/`; empty otherwise.
    #[serde(default, skip_serializing_if = "crate::gem_boundary::GemBoundary::is_empty")]
    pub gem_boundary: crate::gem_boundary::GemBoundary,
    /// The gem and DSL facts of the extensions `roundhouse.yml` lists
    /// ([`crate::extensions`]), loaded at ingest for this app alone. Empty
    /// when it lists none.
    #[serde(default, skip_serializing_if = "crate::extensions::Extensions::is_empty")]
    pub extensions: crate::extensions::Extensions,
    /// What the files `roundhouse.yml`'s `exclude` leaves out define, for
    /// the diagnostic at a use of one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_constants: Vec<ExcludedConstant>,
    /// `roundhouse.yml`'s `spinel.int_overflow` (`promote`, `wrap`), handed
    /// to Spinel as `--int-overflow`. Provisional: an app should not have
    /// to choose this, and the setting is to go once the need is decided
    /// without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spinel_int_overflow: Option<String>,
    /// Attributes the app (and its gems) add to Action Text's sanitizer
    /// allow-list at boot — `ActionText::ContentHelper.allowed_attributes`
    /// as the initializers leave it, minus the framework defaults the
    /// runtime already has. Resolved to literals at ingest
    /// (`ingest::app::content_helper_attribute_additions`); rendered into
    /// the runtime's generated `ContentHelper.app_allowed_attributes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_helper_allowed_attributes: Vec<String>,
    /// Tags the app adds the same way — `allowed_tags=` in a
    /// `to_prepare` / initializer (campfire's
    /// `ContentFilters::EDITOR_FORMATTING_TAGS`). Rendered into
    /// `ContentHelper.app_allowed_tags`. Needed once sanitize runs on
    /// render: without it, editor markup (`s`/`u`/table) is stripped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_helper_allowed_tags: Vec<String>,
    /// Call-site-unified parameter types, written by the analyzer's
    /// fixpoint (`unify_params_from_call_sites`) as its last act and
    /// read by lowerings that build method signatures — the controller
    /// lowering's private-helper params were pinned `untyped` before
    /// this channel existed, which dissolved everything reached
    /// through such a param (campfire's `broadcast_create_room(room)`
    /// took the typed `Room` its one caller passes, and `room` still
    /// widened every chain under it to poly). Keyed like the
    /// analyzer's own table: (declaring class, method) → positional
    /// param types, `Ty::Var` where no call site contributed.
    #[serde(skip)]
    pub inferred_method_params: HashMap<(ClassId, Symbol), Vec<Ty>>,
    /// Parameters an app method reads as a relation (`analyze::relation_params`), set by analysis for the lowering.
    #[serde(skip)]
    pub relation_params: crate::analyze::relation_params::RelationParams,
    /// Source files the text pipeline cannot represent — every emitted
    /// file's content is a `String`, so an app's images, fonts and
    /// binary test fixtures were silently dropped on the floor. Carried
    /// as `(relative path, bytes)` and copied VERBATIM into the emitted
    /// tree; there is nothing to transpile in a JPEG. Compiled Propshaft
    /// assets use the same byte channel so binary and text assets are
    /// copied together.
    ///
    /// `serde(skip)`: these are a passthrough concern, not IR. The app
    /// JSON round-trip feeds the analyzer and the browser IDE, and
    /// neither has any use for blob bytes — encoding them as JSON number
    /// arrays would bloat every dump for nothing.
    #[serde(skip)]
    pub binary_assets: Vec<(String, Vec<u8>)>,
    /// `config/locales` for the default locale (see `crate::i18n`).
    #[serde(default, skip_serializing_if = "crate::i18n::Catalog::is_empty")]
    pub i18n: std::sync::Arc<crate::i18n::Catalog>,
    /// The sites of a `t` whose answer differs by locale
    /// (`lower::i18n_translate`), whose entries the ruby-family trees write
    /// to the translation table the runtime reads.
    #[serde(skip)]
    pub i18n_table: Vec<crate::lower::i18n_translate::TableSite>,
    /// The `t` calls left to `I18n.translate_runtime`, which reads the
    /// app's whole catalog (written beside the table) when it runs.
    #[serde(skip)]
    pub i18n_runtime_sites: Vec<crate::span::Span>,
    /// Every `t` that reads the translation table or the catalog when it
    /// runs: the Ruby-family runtime alone carries them.
    #[serde(skip)]
    pub i18n_table_sites: Vec<crate::span::Span>,
    /// App-helper method registry: maps each method name defined in an
    /// `app/helpers/*.rb` module to the helper module (`ClassId`) that
    /// defines it. Rails mixes all helper modules into every view, so a
    /// bare `avatar_img(...)` in a template should resolve to the helper
    /// that declares it. The ruby emit-path helper-lowering pass uses this
    /// to (a) rewrite such bare calls to `<Module>.method(...)` and (b)
    /// emit the helper modules as module-functions. Last-writer-wins on a
    /// name collision (mirrors Rails include order). Empty when the app
    /// ships no helpers or only empty helper modules (the blog).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub helper_method_index: HashMap<Symbol, ClassId>,
    /// Controller methods the app declared view-visible with Rails'
    /// `helper_method :name`. A view lowers to a module function with no
    /// controller instance, so a bare call to one of these routes
    /// through the per-dispatch `ActionController::Current.controller`
    /// — the same seam `flash` and `cookies` already use.
    ///
    /// Distinct from [`Self::helper_method_index`], which maps a name to
    /// the `app/helpers/` MODULE that defines it. This one names methods
    /// that live on the CONTROLLER.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub view_visible_controller_methods: BTreeSet<Symbol>,
    /// Not derived from the controllers later: a macro's or gem's declaration leaves no statement on them (#1690).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub helper_method_declarers: BTreeMap<Symbol, BTreeSet<ClassId>>,
    /// Methods of a helper object the app builds at load time from a
    /// YAML table (`WebUrlHelpers = WebUrlHelpersFactory.create(
    /// YAML.load_file(…)["paths"])`), keyed by the constant. The names
    /// come from the table's keys and the factory's `define_method`
    /// suffixes — see [`crate::ingest::generated_helpers`]. A registry
    /// fact for the analyzer only: the constant's initializer still
    /// builds the object at runtime, so nothing is emitted for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub generated_helper_methods: BTreeMap<ClassId, BTreeSet<Symbol>>,
    /// Model class names a `GlobalID::Locator.locate(gid, only: K)`
    /// call site names, collected by [`crate::lower::global_id_locate`]
    /// as it rewrites each site to a per-model `locate_<model>`.
    ///
    /// The generic `locate` takes its finder as a CLASS OBJECT, and a
    /// class object has no singleton on a strict target — `only.find`
    /// emits a call to a class method `ActiveRecord::Base` never
    /// defines (matz/spinel#4217). The set is what
    /// `project::apply_global_id_locate` needs to write one
    /// specialization per model into `runtime/global_id_locator.rb`,
    /// where the finder is spelled as a literal constant.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub global_id_locate_models: BTreeSet<Symbol>,
    /// Model class names a `GlobalID::Locator.locate_signed(sgid,
    /// only: K, for:)` call site names. Same monomorphize reason as
    /// [`Self::global_id_locate_models`]; the generated entry point is
    /// `locate_signed_<model>(sgid, purpose)`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub global_id_locate_signed_models: BTreeSet<Symbol>,
    /// How each job's arguments are written to an ActiveJob payload, or
    /// why the job keeps its Proc. Worked out by
    /// [`crate::lower::job_payload::plan_jobs`] from the job's call
    /// sites; read by the Ruby emitter's enqueue rewrite and by
    /// `project::apply_job_registry`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub job_plans: Vec<crate::lower::job_payload::JobPlan>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enqueues_job_instances: bool,
    /// Under `queue_adapter :sidekiq`, how each native Sidekiq worker's
    /// arguments are written to its envelope, and the envelope's head
    /// from its `sidekiq_options`, or why it can't be pushed. Worked out
    /// by [`crate::lower::sidekiq_native::plan_workers`]; read by the
    /// Ruby emitter's enqueue rewrite and by `project::apply_job_registry`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_plans: Vec<crate::lower::sidekiq_native::NativePlan>,
    /// The ActiveJob queue adapter the app configures, as a name
    /// (`config.active_job.queue_adapter = :sidekiq` gives `"sidekiq"`).
    /// Read at ingest from `config/application.rb`, then
    /// `config/environments/production.rb`, then `config/initializers`,
    /// the last setting winning, then from `self.queue_adapter =` in
    /// `ApplicationJob`, which covers every job and so overrides them;
    /// `None` when nothing sets it or the last
    /// setting isn't a literal. Only `"sidekiq"` changes what is emitted
    /// (jobs are pushed to Redis on the Ruby family); any other adapter
    /// keeps the in-process queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_adapter: Option<String>,
    /// `Jbuilder.key_format camelize: :lower` and its like in an initializer, as the statements a template would write them with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jbuilder_defaults: Vec<Expr>,
    /// The Redis the app's `Sidekiq.configure_client` block names
    /// (`config.redis = { url: …, password: …, db: …, timeout: … }`),
    /// read at ingest from `config/initializers`. It is the only source
    /// of where jobs are pushed: a tree on `:sidekiq` without a `url:`
    /// here is an ingest error, with no fallback to `REDIS_PROVIDER`,
    /// `REDIS_URL` or localhost. A key it can't honor is an error on
    /// `:sidekiq` (see `ingest::app::sidekiq_redis_key`).
    #[serde(default, skip_serializing_if = "SidekiqRedisConfig::is_empty")]
    pub sidekiq_redis: SidekiqRedisConfig,
    /// The worker's defaults from `config/sidekiq.yml` (concurrency,
    /// timeout, queues), read at ingest by `ingest::sidekiq_yml`. The
    /// worker's own `-c`, `-t` and `-q` win over them.
    #[serde(default, skip_serializing_if = "SidekiqWorkerDefaults::is_empty")]
    pub sidekiq_worker: SidekiqWorkerDefaults,
    /// `config/cable.yml`'s production Redis, when its adapter is
    /// `redis`, read at ingest by `ingest::cable_yml`. A tree on
    /// `:sidekiq` then sends every broadcast through it, so one a
    /// worker makes reaches the web processes' sockets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cable_redis: Option<CableRedisConfig>,
    /// `config/cable.yml`'s production `adapter: solid_cable`, read at
    /// ingest by `ingest::cable_yml::parse_solid`, with the SQLite file of
    /// the database it writes (config/database.yml's production
    /// configuration that `connects_to` names, else the primary). The
    /// Ruby tree then sends every broadcast through that file, so one a
    /// Puma worker makes reaches the sockets of the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cable_solid: Option<CableSolidConfig>,
    /// The environments whose `Rails.cache` is solid_cache's store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solid_cache: Vec<SolidCacheConfig>,
    /// The environments whose jobs are kept in solid_queue's tables, for an app that carries none of its models.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solid_queue: Vec<SolidQueueConfig>,
    /// What kaminari's own relation methods read, for an app that limits its pages.
    #[serde(default, skip_serializing_if = "KaminariLimits::is_empty")]
    pub kaminari_limits: KaminariLimits,
    /// Model names whose attachment sgid the app resolves even when
    /// its SIGNATURE fails — campfire's `%w[ User ]`, read by
    /// [`crate::ingest::on_load_reopen`] from the `from_node` reopen
    /// in its `lib/rails_ext/`, so that rotating `SECRET_KEY_BASE`
    /// does not orphan every @mention. In source order, as the app
    /// wrote them. `project::apply_attachable_locate` writes the list
    /// into the emitted `global_id_locator.rb` as
    /// `ActionText::Attachment.permitted_without_signature`; empty for
    /// every app without the reopen, where a tampered sgid is missing
    /// as it is in stock Rails.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachable_unsigned_models: Vec<Symbol>,
    /// Pending `on_load(:active_storage_attachment)` includes-only
    /// reopens: `(model_name, module_paths)`. File order can visit the
    /// load-hook file before the model; ingest applies these once
    /// `app.models` is complete, just before the concern splice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_attachment_on_load: Vec<(Symbol, Vec<Symbol>)>,
    /// Modules `include`d inside `ActiveSupport.on_load(:active_record)`
    /// that provide class-method macros. Mixin instance methods are not
    /// installed. Expansion treats these as an explicit provider origin
    /// (not a seeded `include` set on every model).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_hook_class_macros: Vec<ClassId>,
    /// The models' class methods whose every call was a macro call ingest expanded, for a target that defines no
    /// method as it runs. Kept until analysis is done: what they write types the class's variables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spent_model_macros: Vec<(ClassId, Symbol)>,
    /// The modules a model macro's body includes into the model (devise's
    /// `devise :database_authenticatable`), written in the call's place
    /// (`configured_superclass::expand_model_mixin_macros`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub macro_includes: Vec<(ClassId, ClassId)>,
    /// The model macro calls those includes took the place of, as written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expanded_macro_calls: Vec<(ClassId, crate::expr::Expr)>,
    /// Modules `extend`ed inside `ActiveSupport.on_load(:active_record)`:
    /// their instance methods are class-method macros on every model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_hook_extended_macros: Vec<ClassId>,
    /// Constants written on ActiveRecord::Base inside `ActiveSupport.on_load(:active_record)` (`self::X = Const`,
    /// orm_adapter's `self::OrmAdapter = ::OrmAdapter::ActiveRecord`): the name, the constant path it holds as written
    /// (a leading empty segment when rooted), and the hook's lexical nesting outermost first, one full name per header.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_hook_constants: Vec<(Symbol, Vec<Symbol>, Vec<Symbol>)>,
    /// Class methods a model took from a module only it extends
    /// (`ingest::extend_splice`), by name.
    #[serde(default, skip_serializing_if = "std::collections::HashSet::is_empty")]
    pub spliced_class_methods: crate::det::HashSet<Symbol>,
    /// The `time_tag` calls `ingest::time_tag` rewrote to the `tag.time`
    /// builder, by span: `project::report_time_tag_calls` refuses them on the
    /// targets whose `iso8601` of a record's time differs from Rails'. Each
    /// with its literal `format:`, which `lower::time_tag_text` reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_tag_calls: Vec<(crate::span::Span, Option<crate::expr::Literal>)>,
    /// Partial → local name → type, harvested by the analyzer from the
    /// RENDER SITES that pass each local (`render partial: "form",
    /// locals: { new_message: @new_message }` with `@new_message` typed
    /// `Message` by the controller's `Message.new`).
    ///
    /// The analyzer already computed this to seed each partial's body
    /// typing; recording it on the App is what lets the LOWERER stamp
    /// the same fact into the emitted signature. Without it the view
    /// lowerer can only guess a param's type from its NAME (`user` →
    /// `User`), so a local whose name isn't a model — lobsters'
    /// `new_message` — emits `untyped` and every read off it refuses on
    /// the strict targets, even though the analyzer knew the type all
    /// along. Empty for apps whose partials take no locals.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub partial_local_types: HashMap<Symbol, HashMap<Symbol, Ty>>,
    /// View → ivar name → type: the CONTROLLER-side ivar context each
    /// view renders against (`settings/index` sees `@edit_user: User`
    /// because the action assigns `@user.dup`), propagated transitively
    /// onto partials.
    ///
    /// The naming convention gets an ivar's type right whenever the name
    /// IS the model (`@user` → User) and cannot possibly get it right
    /// otherwise. `form_with model: @edit_user` is the case that bites:
    /// Rails names its fields from the RECORD's `param_key`
    /// (`user[username]`), and with no type for `@edit_user` the lowerer
    /// falls back to the view directory (`setting[username]`) — every
    /// field name and id on /settings wrong. The analyzer already
    /// computed this context to type each view body; recording it is
    /// what lets the lowerer name the form after the record.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub view_ivar_types: HashMap<Symbol, HashMap<Symbol, Ty>>,
    /// Methods whose result Rails would treat as an html-safe buffer,
    /// because their body ends in `<e>.html_safe` (lobsters'
    /// `Hat#to_html_label`). The mark is a VALUE-level fact in Rails,
    /// carried by a String subclass the shared runtime cannot have, so
    /// `lower::html_safe` records it here and erases the call. The view
    /// lowerer consults it before wrapping an interpolation in
    /// `html_escape` — escaping a marked result ships literal
    /// `&lt;span&gt;` markup to the page.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub html_safe_methods: BTreeSet<Symbol>,
    /// The same marks with the class that defines each (`(class,
    /// method)`), for a reader that knows the owner: two helper modules
    /// can define one name, and only one of them mark it.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub html_safe_method_owners: BTreeSet<(String, String)>,
    /// The same marks as `(class, method, singleton)`: `def self.badge`
    /// and `def badge` on one class are separate definitions, and either
    /// can be the marked one.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub html_safe_method_defs: BTreeSet<(String, String, bool)>,
    /// The definitions whose EVERY return is marked (a tag builder's element, or `.html_safe` on each branch), as
    /// `(class, method, singleton)`: what a helper's `link_to` label may be written unescaped on.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub html_safe_whole_defs: BTreeSet<(String, String, bool)>,
    /// The marked methods that answer text on some path, each with a copy for the view (`markup_text::twin_name`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub html_safe_twins: BTreeSet<(String, String, bool)>,
    /// App-registered `to_fs` formats from `config/initializers/`, in
    /// both spellings Rails accepts: the current
    /// `ActiveSupport::TimeFormats.register(:name, fmt)` and the
    /// deprecated `Time::DATE_FORMATS[:name] = fmt` (campfire's
    /// `time_formats.rb` defines `:epoch` as
    /// `->(time) { (time.to_f * 1000).to_i }`).
    ///
    /// Recorded because `to_fs(:name)` is otherwise unknowable and
    /// Rails' fallback for an unknown format is `to_s` — a completely
    /// different value, silently. `lower::time_current` expands each
    /// call site from this. Empty for apps that register no formats.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub time_formats: BTreeMap<Symbol, TimeFormat>,
    /// The names an app registers in `Date::DATE_FORMATS`, the Date's own
    /// table, which a Date's `to_fs` reads instead of the Time one. Only
    /// the names are kept: a Date's call under one of them is left as
    /// written (`lower::time_current`), not formatted.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub date_format_names: BTreeSet<Symbol>,
    /// `X.prepend Y` / `X.include Y` registered by a
    /// `config/initializers/` file — the one initializer shape that
    /// CHANGES METHOD LOOKUP, and therefore the one a tree cannot
    /// silently drop.
    ///
    /// campfire's `turbo_streams_authorization.rb` is the case that
    /// forced this: `Turbo::StreamsChannel.prepend
    /// RoomStreamsAreAuthorized` is what makes `RoomMessagesChannel`
    /// the only door onto a room's message stream. The concern itself
    /// ingests (it lives in `app/channels/concerns/`), so dropping the
    /// prepend left the guard defined and unreachable — a security
    /// control present in the tree and not in the lookup chain.
    ///
    /// Recorded here rather than executed at ingest because the mixin
    /// only means something once BOTH constants exist in the emitted
    /// tree; `lower::module_mixins` drops the ones that cannot resolve
    /// and reports them, so a tree never carries a line that would
    /// NameError at boot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_mixins: Vec<ModuleMixin>,
    /// Generated body of `runtime/active_record/app_rake_tasks.rb` when
    /// `lib/tasks` prepends onto `ActiveRecord::Tasks::DatabaseTasks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rake_tasks_source: Option<String>,
    /// Why a `.rake` file was not installed. The sentence is the warning.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rake_task_gaps: Vec<String>,
    /// `X.before_action :m[, only: …]` registered by a
    /// `config/initializers/` file — the mixin's companion: an app
    /// that mixes a guard INTO a framework controller also has to
    /// tell that controller to RUN it, and Rails apps write the two
    /// lines together. campfire's `active_storage_authentication.rb`
    /// includes `ActiveStorageAuthentication` into Active Storage's
    /// direct-upload controllers and adds the `before_action` that
    /// makes an anonymous upload a 401. Same standing as
    /// `module_mixins`: recorded at ingest, resolved by
    /// `lower::module_mixins`, which keeps only a filter onto a
    /// runtime controller that carries the seam and whose method a
    /// kept mixin supplies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initializer_filters: Vec<InitializerFilter>,
    /// The names a host initializer `def`s at its top level: methods on
    /// Object, which the emitted app does not define.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initializer_defs: Vec<crate::ident::Symbol>,
    /// Literal settings on a gem package's config receiver, from
    /// `config/initializers/` (`ingest::gem_package_settings`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gem_package_settings: Vec<GemPackageSetting>,
    /// Installed gems compiled from source because the app's code needs
    /// them and nothing models or ports them (`ingest::auto_source_gems`).
    /// The Spinel tree carries their code; the ruby family loads the real
    /// gem instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_source_gems: Vec<String>,
    /// Those of `auto_source_gems` that nothing names, compiled for a gem they depend on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_source_extenders: Vec<String>,
    /// Not in the classes themselves: ingest reads them with the alias resolved, and Spinel refuses the alias by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_alias_uses: Vec<crate::dialect::FileAliasUse>,
    /// Installed gems with a C extension the app's code needs, as `auto_source_gems` finds them, that the Spinel tree
    /// carries unchanged as spin path packages: Spinel's C extension layer builds their `ext/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extension_gems: Vec<String>,
    /// `X.after_action(only: …) { response.set_header(k, v) }` from a
    /// `config/initializers/` file, bare or inside `ActiveSupport.on_load`:
    /// campfire marks the disk service's file responses cacheable this
    /// way. Resolved by `lower::module_mixins` against the same runtime
    /// seams as `initializer_filters`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initializer_response_headers: Vec<InitializerResponseHeader>,
    /// Whether ingest generated the after_initialize runner module
    /// ([`AFTER_INITIALIZE_RUNNER`], `ingest::after_initialize`), so the
    /// emitted entries call its `run`. Recorded, not inferred from the name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub runs_after_initialize: bool,
    /// `ActionView::PartialRenderer.collection_cache = Store.reader` from
    /// a `config/initializers/` file (bare or inside `to_prepare`): the
    /// store cached collection renders read and write. campfire points
    /// it at its bounded `FragmentCache.store`. Recorded at ingest as the
    /// receiver constant and its argument-less class method (or
    /// `Rails.cache`), resolved by `lower::module_mixins`, written at the
    /// end of the ruby family's and spinel's `boot.rb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_cache_store: Option<CollectionCacheStore>,
    /// Standard libraries the app's own files require (`require
    /// "io/console"` at the top of a channel, `require "pty"` in a
    /// service), sorted and deduplicated. The emitted files do not carry
    /// their source's requires, so the ruby-family trees write these
    /// into `boot.rb`, which every program built from the tree loads:
    /// a production Rails app eager-loads every file at boot, so the
    /// libraries are loaded before any request either way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_requires: Vec<String>,
    /// SQL functions an initializer registers on every SQLite
    /// connection (`raw_connection.create_function("regexp", 2) do …`,
    /// `create_aggregate("stddev", 1) do step … finalize … end`).
    /// Lobsters' raw-SQL flag statistics call `stddev(…)`, so without
    /// them the query fails with "no such function". Each body is an
    /// ordinary method; installing them is per-lane runtime glue — see
    /// [`SqlFunction`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sql_functions: Vec<SqlFunction>,
    /// `config/database.yml`'s per-environment `pragmas:` for the
    /// primary database, as `PRAGMA name = value` statements the Db
    /// shims run on every connection after their own (see
    /// `ingest::database_yml`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database_pragmas: Vec<(String, Vec<String>)>,
    /// `config/storage.yml`'s Disk `root:` per environment (see
    /// `ingest::storage_yml`), which the disk service stores files under.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub storage_roots: Vec<(String, String)>,
    /// Whether every file that the app's `config_for` calls name answers
    /// an `ActiveSupport::OrderedOptions` (see `ingest::config_for`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub config_for_options: bool,
    /// `config/database.yml`'s per-environment `pragmas:` for the primary
    /// database with typed YAML scalar values, exposed in
    /// `ActiveRecord::Base.connection_db_config.configuration_hash[:pragmas]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database_pragma_options: Vec<(String, Vec<(String, crate::database::PragmaValue)>)>,
    /// `config/database.yml`'s per-environment `timeout:` for the primary
    /// database (in milliseconds), exposed in `configuration_hash[:timeout]`
    /// and applied to SQLite's busy handler.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database_timeouts: Vec<(String, u32)>,
    /// `config/database.yml`'s per-environment pool size for the primary
    /// database (`max_connections:`, or `pool:`), when a literal: the
    /// Db shims' pool when `configure` is not given one (see
    /// `ingest::database_yml::database_pool_sizes`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database_pool_sizes: Vec<(String, u32)>,
    /// `config/database.yml`'s configurations, every environment's,
    /// resolved at build time ([`crate::database`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub databases: Vec<crate::database::Database>,
    /// Each model's database, read from source (`connects_to` through
    /// its ancestry). Empty when every model runs on the primary.
    #[serde(default, skip_serializing_if = "indexmap::IndexMap::is_empty")]
    pub model_databases: indexmap::IndexMap<ClassId, crate::database::ModelDatabase>,
    /// Database-identity facts the emitted runtime does not carry (a
    /// second database, unresolvable routing, and as warnings a
    /// configuration build-time resolution cannot read), reported by
    /// `analyze::database_identity`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database_refusals: Vec<crate::database::DatabaseRefusal>,
    /// The shard and role pools of an app whose one connection class
    /// routes every model; none for any other app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_routes: Option<crate::database::DatabaseRoutes>,
    /// Support files (`lib/`, a gem's source, …) whose class ingest
    /// failed, each at the construct that failed it: the walk goes on
    /// without the file, and `analyze` reports it there
    /// (`error[ingest_unsupported]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ingest_drops: Vec<IngestDrop>,
    /// Test classes ingest left out because the runtime has no harness
    /// for their framework base (`ActionMailer::TestCase`): their tests
    /// are not emitted, and `analyze` reports each as a warning, since
    /// the app itself is whole.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_drops: Vec<IngestDrop>,
    /// Each support file (`lib/`, a gem's source, …) with the classes and
    /// modules it declares outside a load-time conditional, by source path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library_class_files: Vec<(String, Vec<ClassId>)>,
    /// The app's `Rails::Application` subclass from
    /// `config/application.rb` (e.g. `Lobsters::Application`),
    /// reparented at ingest onto `Rails::Application` itself. Its
    /// instance methods are app config (`read_only?`, `name`, `domain`,
    /// `ssl?`) reached at runtime via `Rails.application.<m>` — the
    /// runtime shim memoizes `Rails::Application.new`, so emitting the
    /// class as a reopen makes them reachable regardless of require
    /// order (the app namespace is never referenced at runtime and
    /// drops out). None when the app has no config/application.rb or
    /// its class defines no methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rails_application: Option<LibraryClass>,
    /// Filters declared inside a concern module's `included do` block
    /// (`AccountOwnedConcern` → its `before_action :set_account, …`
    /// lines), keyed by the module. Rails runs these as if written in
    /// each including class; analyze extends every includer's filter
    /// chain from this map so concern-seeded ivars (`@account`) resolve
    /// in actions and views. Populated by the concern-module arms of
    /// the app walk; empty for apps without concerns.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_filters: HashMap<ClassId, Vec<Filter>>,
    /// Callback declarations in a concern's `included do` block that ingest
    /// could not read, keyed by the module, as `(file, message)`. They
    /// refuse the compile only once a controller registers the concern
    /// (`ingest::app::refuse_unread_concern_filters`): the block has no
    /// effect on an app that never includes it in a controller.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_filter_refusals: HashMap<ClassId, Vec<(String, String)>>,
    /// Modules known not to be Concerns. Ruby does not run the `included`
    /// hooks of what such a module includes on the module's own includers,
    /// so filter registration stops there; its methods still arrive.
    #[serde(default, skip_serializing_if = "crate::det::HashSet::is_empty")]
    pub plain_mixins: crate::det::HashSet<ClassId>,
    /// Modules whose `def self.included` hook registers controller filters,
    /// read or refused. Such a filter says nothing about Concern identity.
    #[serde(default, skip_serializing_if = "crate::det::HashSet::is_empty")]
    pub concern_hook_modules: crate::det::HashSet<ClassId>,
    /// Name spans of the hooks fully read into `concern_filters`, left out
    /// of the emitted module: nothing is left for them to do at load.
    #[serde(default, skip_serializing_if = "crate::det::HashSet::is_empty")]
    pub modelled_included_hooks: crate::det::HashSet<crate::span::Span>,
    /// The hooks among those with a filter no guard stands in front of:
    /// on a class that is not a controller it raises or calls that
    /// class's own macro, even where `respond_to?` would say no.
    #[serde(default, skip_serializing_if = "crate::det::HashSet::is_empty")]
    pub unguarded_included_hooks: crate::det::HashSet<crate::span::Span>,
    /// graphql-ruby object types (`ingest::graphql_ruby`), for the
    /// analyzer only; their synthesized methods leave at lowering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphql_types: Vec<crate::dialect::GraphqlObjectType>,
    /// Signatures `ingest::graphql_ruby` declared in `rbs_signatures`
    /// (field arguments, input object readers), removed with the
    /// synthesized methods at lowering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphql_signatures: Vec<(ClassId, Symbol)>,
    /// Original unspecialized bodies replaced by `NotImplementedError`
    /// fallbacks during `ingest::class_new_factory`, restored during
    /// post-analyze lowering on targets that execute them dynamically
    /// (Ruby / JRuby).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub class_method_factory_fallbacks: Vec<ClassMethodFactoryFallback>,
    /// Base `def self.<attr>; nil; end` stubs synthesized only on AOT targets
    /// where `self.class.<attr>` needs a concrete base dispatch entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub class_method_factory_aot_attrs: Vec<(ClassId, Symbol, crate::span::Span)>,
    /// Provenance for concern METHODS spliced into a controller:
    /// controller → (method name → the module it was cut from).
    /// `splice_concerns_into_controllers` copies a concern's methods
    /// into every includer; the copy is then typed against THAT
    /// controller's ivar environment, which is wrong when the concern
    /// is included high in the chain. campfire puts
    /// `include TrackedRoomVisit` on ApplicationController, whose
    /// `remember_last_room_visited` reads `@room` — a ivar
    /// ApplicationController never sets, because the concern's method
    /// runs as a before_action on the Rooms controllers below it. The
    /// honest seed is the union across includers, which
    /// `concern_ivar_env` already computes; this map is what lets the
    /// seeding site find it. Filters carry the same fact in
    /// `Filter::from_concern`; methods had nowhere to put it.
    ///
    /// Analysis-only, so it lives beside the app rather than on
    /// `Action`: no emitter needs it (the splice is already a verbatim
    /// copy by the time one runs), and a field on `Action` would touch
    /// every construction site including a dozen in tests.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_spliced_actions: HashMap<ClassId, HashMap<Symbol, ClassId>>,
    /// The class each name a controller builds from its path and action finds (`analyze::action_names`): the closed
    /// lookup of a target with no `const_get` by name has to answer them, an inherited constant's included.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub named_constants: std::collections::BTreeMap<String, ClassId>,
    /// Templates no action, route or render reaches
    /// (`ingest::unreachable_views`): kept and emitted, but their errors
    /// are reported as warnings, since Rails never runs them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unreachable_views: BTreeSet<Symbol>,
    /// A pagy before 43's extras and `Pagy::DEFAULT[...] =` settings, as
    /// the initializers write them (`ingest::pagy::read_settings`).
    #[serde(default)]
    pub pagy: PagyConfig,
    /// The block renders `ingest::yield_partials` turned into a render of a
    /// partial copy, by the call's span: off the ruby family still refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub yield_specialized: Vec<crate::span::Span>,
    /// The partials `ingest::yield_partials` copied for a block render: named only by a render of their own name,
    /// since each such call now renders the copy (`ingest::unreachable_views`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub yield_originals: BTreeSet<Symbol>,
    /// The `app/helpers` modules' diagnostics, taken before the
    /// post-analyze lowerings rewrite their bodies; `None` until then,
    /// and on a path that never lowers (`check`), where they are
    /// computed from the bodies as they stand.
    #[serde(skip)]
    pub helper_diagnostics: Option<Vec<crate::diagnostic::Diagnostic>>,
    /// Associations whose class nothing in the program defines (a gem's
    /// model: `has_many :widgets, class_name: "Vendor::Widget"`), refused
    /// as naming that constant is; set by analysis.
    #[serde(skip)]
    pub unknown_association_targets: Vec<crate::diagnostic::Diagnostic>,
    /// Not found by `diagnose`, which has no class registry: `analyze::attr_writes` sets it.
    #[serde(skip)]
    pub missing_attribute_writers: Vec<crate::diagnostic::Diagnostic>,
    /// Every `app/helpers/**/*_helper.rb` module, including one whose
    /// method names a later helper all redefines (and so owns in
    /// `helper_method_index`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub helper_modules: BTreeSet<ClassId>,
    /// The helper method behind each view `lower::view_to_library::app_helpers` adds, which holds a value and not a page.
    #[serde(skip)]
    pub helper_views: std::collections::BTreeMap<Symbol, crate::dialect::MethodDef>,
    /// The class-side twin of `concern_spliced_actions`: concern methods
    /// `splice_concern_class_methods_into_includers` copied onto a model
    /// or library class, keyed includer → method → the source module.
    ///
    /// The module keeps its own copy of that `def` (dead there, since
    /// `include` never carries a singleton method), so ONE method now
    /// has two `MethodDef`s in two classes. Call sites are recorded
    /// against the receiver — `User.create_bot!` — and without this map
    /// nothing connects them to the module's copy, which is the one the
    /// sidecar beside `app/models/user/bot.rb` is written from. The two
    /// descriptions then disagree about the parameter types.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_spliced_class_methods: HashMap<ClassId, HashMap<Symbol, ClassId>>,
    /// The name spans of the class-side methods a concern's `class_methods
    /// do` / `module ClassMethods` declares. Rails gives them to includers
    /// only, never to the module itself (`lower::spliced_concern_bodies`).
    #[serde(default, skip_serializing_if = "crate::det::HashSet::is_empty")]
    pub concern_class_side_spans: crate::det::HashSet<crate::span::Span>,
    /// Methods pruned off concern modules by `lower::spliced_concern_bodies`
    /// (`class_methods` / `module ClassMethods` husks and controller-spliced
    /// instance copies), preserved by name and receiver side so downstream
    /// provenance checks (`analyze::forwarding`) still see every method name
    /// a module declared.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub pruned_concern_methods: HashMap<ClassId, BTreeSet<(crate::dialect::MethodReceiver, Symbol)>>,
    /// Model DSL declared inside a concern module's `included do`
    /// (`Account::Associations` → its `has_many :statuses` etc.),
    /// keyed by the module and classified as the same
    /// [`ModelBodyItem`]s a model body carries. Rails evaluates the
    /// block in each including model; analyze registers these items
    /// on every includer (associations as typed readers/writers,
    /// scopes as relation-returning class methods) so dispatch and
    /// completion see the mixed-in surface. Registry-level only for
    /// now — the items are deliberately NOT spliced into `Model.body`,
    /// keeping source round-trip exact; a transpile-grade splice (with
    /// item provenance) can follow when emission needs it.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_model_items: HashMap<ClassId, Vec<ModelBodyItem>>,
    /// Items an `included do` block declares behind a guard on the
    /// includer (`has_many :x if self == Account`, `unless in?([A, B])`),
    /// keyed by module. `included do` runs with `self` bound to each
    /// includer, so the guard is answered per includer when the module
    /// is spliced: the item goes to the includers it admits and no
    /// other. Kept apart from `concern_model_items`, which every
    /// includer receives; each item records where it stood among those,
    /// so the splice keeps source order.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_guarded_items: HashMap<ClassId, Vec<ConcernGuardedItem>>,
    /// The class-variable seeds a concern's `included do` block sets on
    /// each includer, keyed by module. `included do cattr_accessor :cap,
    /// default: 3 end` runs in the includer's class body there, so the
    /// block's expansion is the includer's accessors AND its `@@cap =
    /// 3`; the splice hands both to the model that includes the module.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_class_attr_defaults: HashMap<ClassId, indexmap::IndexMap<Symbol, Expr>>,
    /// Model DSL declared inside a concern module's `prepended do`, keyed
    /// by the module, exactly as [`App::concern_model_items`] holds an
    /// `included do` block's. Rails runs the block in the class that
    /// `prepend`s the module, so the splice gives these to that class.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_prepended_items: HashMap<ClassId, Vec<ModelBodyItem>>,
    /// A concern's `included do` `alias_method :to, :from` of two literal
    /// symbols, keyed by module, in source order. The block runs it on the
    /// includer; the controller splice gives it to each including
    /// controller beside the block's `delegate`s (#2349).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_hook_aliases: HashMap<ClassId, Vec<Expr>>,
    /// What each statement of a concern's `included do` defines on the
    /// includer, keyed by module, with the statement's span: a name, or
    /// `None` for a statement that may define any. The controller splice
    /// leaves a hook's alias out where another statement may define its
    /// name (#2349).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_hook_definers: HashMap<ClassId, Vec<(Option<Symbol>, Span)>>,
    /// The statements of each Concern's `included do` that a model including
    /// it is not given ([`crate::ingest`]'s concern scan), reported there.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_dropped: HashMap<ClassId, Vec<Span>>,
    /// Where each class that isn't a model runs its Concerns' `included do`
    /// blocks, in run order. What a block gave the class keeps the
    /// Concern's spans, whose offsets are another file's: what orders a class
    /// body reads [`LibraryClass::ran`], which has them in their place.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub included_blocks: HashMap<ClassId, Vec<IncludedBlock>>,
    /// Instance-method names a concern's `included do` block (re)defines
    /// (`def x`, `alias_method :x, ...`, `define_method`, `attr_*`), keyed by
    /// module. Those statements are not carried as `concern_model_items`, so
    /// this is the only record that an includer's reader `x` is replaced.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub concern_included_redefs: HashMap<ClassId, Vec<Symbol>>,
    /// `validates_with` calls an STI subclass declares, moved onto its
    /// model ancestor's body (`ingest::sti_validations`): each call's
    /// position and the subclass, whose `is_a?` guards the `validate` the
    /// call expands into. A list, not a map keyed by the position: JSON
    /// takes only string keys, and the ingested App round-trips.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub validates_with_guards: Vec<ValidatesWithGuard>,
    /// Classes that were `ActiveSupport::CurrentAttributes` subclasses
    /// before `ingest::current_attributes` flattened them. Recorded
    /// because that pass CLEARS the parent — nothing downstream could
    /// recognize them afterwards — and the dispatch scaffold needs the
    /// names to emit a per-request `reset`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current_attribute_classes: Vec<ClassId>,
    /// Renderer view → the partial views it renders (`articles/show` →
    /// [`articles/_form`]), harvested from actual render sites as views
    /// are analyzed. The other half of the render graph that
    /// `view_feeders` closes over — persisted for related-file
    /// navigation (view ↔ its partials, partial ↔ its renderers).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub render_edges: HashMap<Symbol, Vec<Symbol>>,
    /// View name (`articles/show`, `articles/_form`, `layouts/application`)
    /// → controllers whose actions feed that view, recorded by analyze
    /// while it harvests the action→view ivar channel (explicit `render`
    /// targets and the implicit action-name convention), the effective-
    /// layout resolution, and the renderer→partial edges (a partial's
    /// feeders are the transitive union of its renderers'). This is the
    /// same linkage the ivar seeding used — persisted so consumers can
    /// trace a view-side symptom back to the controller responsible:
    /// diagnostic gap-attribution (an unresolved `@ivar` in a view whose
    /// feeder had an ingest gap is a coverage note, not a user error)
    /// and, later, controller↔view navigation. Sorted for determinism.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub view_feeders: HashMap<Symbol, Vec<ClassId>>,
    /// Source files read during ingest, indexed by `Span.file`
    /// (`FileId(n)` → `sources[n - 1]`; `FileId(0)` is the synthetic
    /// sentinel). Carries the parsed text so diagnostics can resolve
    /// byte-offset spans to file:line:col without re-reading disk —
    /// which the wasm ingest path couldn't do anyway. Empty for Apps
    /// built by hand in tests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<crate::span::SourceFile>,
    /// Rails' ParamsWrapper default for every controller: wrap a JSON
    /// body under the controller's model name. On when
    /// `config.load_defaults` is 7.0 or later (Rails sets
    /// `action_controller.wrap_parameters_by_default`), unless that key
    /// is set explicitly, or when an initializer calls
    /// `wrap_parameters format: [:json]` (the pre-7.0 generator).
    /// Read by `lower::controller_to_library::params_wrapper`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wrap_parameters_by_default: bool,
    /// Rails writes `autocomplete="off"` on every hidden input: the app's `config.load_defaults` is before 8.1 (or it
    /// sets `config.action_view.remove_hidden_field_autocomplete = false`). Off, the runtime's default, is 8.1's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden_field_autocomplete: bool,
    /// Rails finds no inverse for a `has_many` with a scope unless `inverse_of:` names it: the app's `config.load_defaults` is
    /// before 7.0 (or it sets `config.active_record.automatic_scope_inversing = false`). Off, the runtime's default, is 8.1's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scopes_without_inverse: bool,
    /// Rails wraps every `ActiveSupport::TestCase` example in `Rails.application.executor`
    /// (enabling the ActiveRecord query cache across the test): on when `config.load_defaults`
    /// is 7.0 or later, unless `config.active_support.executor_around_test_case = false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executor_around_test_case: bool,
    /// `ActiveJob::Base.retry_jitter`, app-wide: 0.15 when
    /// `config.load_defaults` is 6.1 or later, else 0.0, unless
    /// `config.active_job.retry_jitter = <number>` sets it (application,
    /// production or an initializer). `retry_on`'s delays use it when the
    /// handler gives no `jitter:` and the job class doesn't set its own.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub active_job_retry_jitter: f64,
    /// Rails' `config.yjit`, which its last boot initializer (`enable_yjit`, railties 8.1.4 `finisher.rb`) hands to
    /// `RubyVM::YJIT.enable`. Read by `ingest::app::read_yjit`, written at the end of the ruby family's `boot.rb` by
    /// `project::apply_yjit`.
    #[serde(default, skip_serializing_if = "Yjit::is_default")]
    pub yjit: Yjit,
    /// The target's runtime defines `ActiveModel::Validator`
    /// (`runtime/ruby/active_model_validator.rb`, the ruby family), so a
    /// `validates_with` class keeps its base instead of being dropped as
    /// an unported Rails subclass. Set by `session::analyze_and_lower_for`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ports_active_model_validator: bool,
    /// The `validates` calls whose custom keys each name an app
    /// `EachValidator` (`ingest::each_validator`), which each target
    /// expands or reports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub each_validator_calls: Vec<EachValidatorCall>,
    /// A model's class-body calls of the one setter macro its base has (`ingest::app_extension_calls`), by span,
    /// each `true` where its String argument is frozen: Ruby, JRuby and Spinel replay them, any other target keeps
    /// the unmodelled call (`session::analyze_and_lower_for`). Not decision bits: `Expr.decisions` has none free.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setter_macro_calls: Vec<(crate::span::Span, bool)>,
    /// Rubydex answers for `sources`, resolved while ingest finished.
    /// The analyzer resolves the sources itself when this is absent.
    #[serde(skip)]
    pub const_resolver: crate::analyze::PreparedConstResolver,
    /// Ingested source apps cannot enter the standalone IR-only analyzer mode
    /// if a caller drops their source table. Persisted across serialization.
    #[serde(default)]
    pub source_index_required: bool,
    /// Per-controller resolved request machinery, computed once by
    /// analyze's parent-chain walk and persisted (the self-describing-IR
    /// move: `run_typing_passes` already built these to seed ivars, and
    /// used to discard them). Keyed by controller class. Consumers —
    /// `ide::traceroute`, the MCP tool, gap attribution — compose over
    /// this instead of re-deriving inheritance + concern splicing.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub controller_resolutions: HashMap<ClassId, ControllerResolution>,
    /// App directory as passed to ingest (`fixtures/real-blog`), `""`
    /// for in-memory trees (map VFS, wasm). `sources` paths keep this
    /// prefix so diagnostics print compiler-cwd-relative (clickable)
    /// locations; consumers that need app-relative paths (source-map
    /// `sources` entries must not differ by ingest mode) strip it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub root: String,
    /// App-layer roots ingest walked, relative to `root`: `["app"]` for
    /// an ordinary Rails app, `["app", "packs/blog/app", …]` for a
    /// Packwerk app whose packages carry their own `app/` tree,
    /// `["app", "lib/billing/app"]` for one with an in-repo engine
    /// (`ingest::app::app_roots`). `app` is always first; the rest are
    /// sorted. Exists so a consumer (today, `check`'s summary line) can
    /// report what got walked without recomputing it from the VFS.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_roots: Vec<String>,
    /// Literal engine namespaces with Rails' relative model naming.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isolated_namespaces: Vec<String>,
}

/// One controller's resolved request machinery: the full filter chain
/// as Rails would execute it (inheritance + concern splicing applied)
/// and the effective layout. Per-controller, not per-action — the
/// chain keeps each filter's `only:`/`except:` gating and any `skip_*`
/// entries, so the per-action view is a cheap filter over this record
/// (apply the gates, drop targets named by an applicable Skip) rather
/// than a duplicated copy per action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ControllerResolution {
    /// Filters in Rails execution order: ancestors' first (oldest
    /// ancestor's declarations first), then this controller's own body
    /// order with concern-contributed filters spliced at their
    /// `include` site. Includes `After` and `Skip` kinds — consumers
    /// pick the subset they care about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filter_chain: Vec<ResolvedFilter>,
    /// The layout templates this controller's actions render in
    /// (`layouts/application`), as `controller_layout` resolves them;
    /// empty when none does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layouts: Vec<Symbol>,
}

/// One hop of a resolved filter chain: the declaration plus the
/// provenance and typed consequences analyze already knew when it
/// seeded ivars through this filter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolvedFilter {
    /// The declaration as written (kind, target method, `only:`/
    /// `except:` gating, symbol-form `if:`/`unless:` guards).
    pub filter: crate::dialect::Filter,
    /// Class or concern module whose body declared this filter — the
    /// trace hop's "defined in AccountOwnedConcern", distinct from the
    /// controller whose chain it landed in.
    pub defined_in: ClassId,
    /// Chain segment that carried the filter in: the controller (or
    /// ancestor) whose class body — an `include` line for concern
    /// filters, the declaration itself otherwise — put this entry in
    /// the chain. Equals `defined_in` for directly-declared filters;
    /// for concern filters it's the includer (`set_locale`: defined_in
    /// `Localized`, included_via `ApplicationController`). Lets
    /// consumers group contiguous runs under two-level headers without
    /// reconstructing segment boundaries from order.
    pub included_via: ClassId,
    /// Ivars the target method's body assigns, with inferred types
    /// (`@account` → `Account`). Empty for `Skip` entries and for
    /// targets analyze couldn't see (e.g. framework-defined).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub assigns: HashMap<Symbol, Ty>,
    /// The target method's effect set (`DbRead`…), so a trace doubles
    /// as a static query profile without re-finding the method body.
    #[serde(default, skip_serializing_if = "crate::effect::EffectSet::is_pure")]
    pub effects: crate::effect::EffectSet,
}

/// What an app registered a `to_fs` format AS. Rails accepts both,
/// and `Time#to_fs` picks between them by asking the value whether it
/// responds to `call`:
///
/// ```ruby
/// formatter.respond_to?(:call) ? formatter.call(self).to_s : strftime(formatter)
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TimeFormat {
    /// A strftime string — `register(:month_and_year, "%B %Y")`.
    Strftime { format: String },
    /// A `->(t) { … }`, as a one-parameter method whose body is the
    /// lambda's. Inlined with the receiver substituted for the
    /// parameter, then `.to_s`, which is what Rails applies to the
    /// call's result above.
    Lambda { method: MethodDef },
}

/// One `X.prepend Y` / `X.include Y` an initializer registers.
///
/// The receiver is stored as WRITTEN (`Turbo::StreamsChannel`), not
/// resolved: a mixin onto a constant this tree does not define is a gap
/// to report, and reporting it needs the app's own spelling.
/// One SQL function an initializer registers with SQLite.
///
/// The block bodies become methods of the `SqlFunctions` module, each
/// taking the SQLite context as its first parameter under the block's
/// own name (`fn`), so a body reads exactly as the app wrote it:
/// `fn.result = …` sets the value, and an aggregate keeps its running
/// state in `fn[:key]`. A `next` that left the block early is a
/// `return` in the method. The context object is the lane's: the
/// sqlite3 gem's function proxy on CRuby.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SqlFunction {
    /// The SQL-visible name (`"stddev"`).
    pub name: String,
    /// Argument count SQLite dispatches on.
    pub arity: usize,
    pub kind: SqlFunctionKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SqlFunctionKind {
    /// `create_function` — one method, called per row.
    Scalar { method: crate::dialect::MethodDef },
    /// `create_aggregate` — `step` per row, `finalize` once.
    Aggregate { step: crate::dialect::MethodDef, finalize: crate::dialect::MethodDef },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModuleMixin {
    /// The constant receiving the module, as the initializer spells it.
    pub target: Symbol,
    /// The module being mixed in.
    pub module: Symbol,
    pub kind: MixinKind,
}

/// [`App::yjit`]: the value every environment starts from, and the environments whose own file sets theirs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Yjit {
    /// From `config.load_defaults`, replaced by a `config.yjit = …` in `config/application.rb` or an initializer.
    pub default: YjitDefault,
    /// `config.yjit = …` in `config/environments/<name>.rb`, by name: on or off in that environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<(String, bool)>,
}

impl Yjit {
    /// Some environment turns YJIT on.
    pub fn turns_on(&self) -> bool {
        self.default != YjitDefault::Off || self.environments.iter().any(|(_, on)| *on)
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `config.yjit` before an environment file sets its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum YjitDefault {
    /// Rails' `@yjit = false`: `config.load_defaults` before 7.2, or none.
    #[default]
    Off,
    /// `config.load_defaults` 7.2 or 8.0, or `config.yjit = true`.
    On,
    /// `config.load_defaults` 8.1 or later: `!Rails.env.local?`, on outside development and test.
    OutsideLocal,
}

/// `ActionView::PartialRenderer.collection_cache = <receiver>.<reader>`:
/// a constant and an argument-less class method on it, as the
/// initializer spells them (`FragmentCache` / `store`, `Rails` / `cache`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CollectionCacheStore {
    pub receiver: Symbol,
    pub reader: Symbol,
}

/// `Rack::MiniProfiler.config.position = "bottom-left"`, kept as written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GemPackageSetting {
    pub gem: String,
    pub setter: String,
    pub statement: String,
    pub span: crate::span::Span,
    /// The value is not a literal, so the statement is not replayed.
    #[serde(default)]
    pub computed: bool,
}

/// `X.before_action :m, only: [:a, …]` from a `config/initializers/`
/// file. `only` empty means every action, as Rails reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InitializerFilter {
    /// The controller receiving the filter, as the initializer spells it.
    pub target: Symbol,
    /// The filter method, which a mixin onto the same target supplies.
    pub method: Symbol,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<Symbol>,
}

/// One header an initializer's `after_action` writes on a framework
/// controller's response. `only` empty means every action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InitializerResponseHeader {
    pub target: Symbol,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<Symbol>,
    pub name: String,
    pub value: String,
}

/// `prepend` inserts AHEAD of the target in the lookup chain, `include`
/// behind it. The distinction is the whole point of campfire's
/// `RoomStreamsAreAuthorized`, whose `subscribed` calls `super` — as an
/// `include` it would never run, because the class defines its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MixinKind {
    Prepend,
    Include,
}

impl MixinKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MixinKind::Prepend => "prepend",
            MixinKind::Include => "include",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct PagyConfig {
    /// Pagy 9: `require "pagy/extras/overflow"`'s mode: `empty_page` (the
    /// extra's own default) unless a `Pagy::DEFAULT[:overflow] =` names
    /// another. `None` without the extra, where the gem raises past the end.
    pub overflow: Option<String>,
    /// Pagy 9: `require "pagy/extras/array"`: `pagy_array` exists.
    pub array: bool,
    /// Pagy 9: `Pagy::DEFAULT[:limit] =`, an Integer literal of at least 1.
    pub default_limit: Option<i64>,
    /// Pagy 9: every `Pagy::DEFAULT[...] =` write (reported as `FrozenError`
    /// on Pagy 43).
    pub default_writes: Vec<(crate::span::Span, String)>,
    /// Pagy 9: every `require "pagy/extras/..."` (reported as `LoadError` on
    /// Pagy 43).
    pub extra_requires: Vec<(crate::span::Span, String)>,
    /// Pagy 9: unmodeled settings (other extra, other `Pagy::DEFAULT` key, or
    /// non-literal value).
    pub unmodeled_v9: Vec<(crate::span::Span, String)>,
    /// Pagy 43: `Pagy::OPTIONS[:limit] =`, an Integer literal of at least 1
    /// before `Pagy::OPTIONS.freeze`.
    pub options_limit: Option<i64>,
    /// Pagy 43: whether a top-level unconditional `Pagy::OPTIONS.freeze` was
    /// seen in `config/initializers/`.
    pub options_frozen: bool,
    /// Every occurrence of `Pagy::OPTIONS` across initializers,
    /// `config/environments/*.rb`, `config/application.rb`, and engine
    /// initializers (reported as `NameError` on Pagy 9).
    pub options_writes: Vec<(crate::span::Span, String)>,
    /// Pagy 43: unmodeled/invalid `Pagy::OPTIONS` occurrences (nested,
    /// conditional, non-`:limit`, write after `.freeze`, `store`/`merge!`/etc.,
    /// or any occurrence outside host `config/initializers/`).
    pub unmodeled_v43: Vec<(crate::span::Span, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct InertiaConfig {
    pub version: String,
    pub encrypt_history: bool,
    pub always_include_errors_hash: bool,
    pub use_script_element_for_initial_page: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ViteManifest {
    pub public_dir: String,
    pub digest: String,
    pub chunks: std::collections::BTreeMap<String, ViteChunk>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ViteChunk {
    pub file: String,
    pub css: Vec<String>,
    pub imports: Vec<String>,
}

/// A Rails-style importmap: one `<name>` → `<path>` entry per
/// pin, in declaration order (Rails preserves order for
/// modulepreload link emission).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Importmap {
    pub pins: Vec<ImportmapPin>,
}

/// What Propshaft looks up as the app runs, for the parts of the runtime that answer without its load path.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AssetTables {
    /// The app's JavaScript by its path in the source.
    pub files: Vec<String>,
    /// Each asset's logical path with its integrity.
    pub assets: Vec<(String, Option<String>)>,
    /// The stylesheets under `app/assets` (`stylesheet_link_tag :app`), and every one served (`:all`), as the tag names them.
    pub app_sheets: Vec<String>,
    pub sheets: Vec<String>,
    /// Why the integrity algorithm could not be read.
    pub unread: Option<String>,
}

/// importmap-rails' `preload:`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Preload {
    #[default]
    Always,
    Never,
    /// On a page of one of these entry points; a Symbol keeps its colon, as it matches no String.
    For(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportmapPin {
    /// Module specifier the page imports (`"application"`,
    /// `"@hotwired/turbo-rails"`, `"controllers/hello_controller"`).
    pub name: String,
    /// Served asset path (`/assets/application.js`,
    /// `/assets/turbo.min.js`, …). Canonical (no fingerprint);
    /// real deployments sprinkle digests in here.
    pub path: String,
    #[serde(default)]
    pub preload: Preload,
    /// `pin_all_from`'s: the app's own file, so one no asset path serves is missing, and no gem's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub of_a_directory: bool,
    #[serde(default, skip_serializing_if = "Integrity::is_none")]
    pub integrity: Integrity,
}

/// A pin's `integrity:`, `None` in a map without `enable_integrity!`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    #[default]
    None,
    /// `true`: the asset's own hash, which `ingest::propshaft` puts in its place.
    OfAsset,
    Hash(String),
}

impl Integrity {
    pub fn is_none(&self) -> bool {
        *self == Integrity::None
    }

    pub fn hash(&self) -> Option<&str> {
        if let Integrity::Hash(hash) = self { Some(hash) } else { None }
    }
}

impl ImportmapPin {
    pub fn new(name: impl Into<String>, path: impl Into<String>) -> Self {
        ImportmapPin { name: name.into(), path: path.into(), preload: Preload::Always, of_a_directory: false, integrity: Integrity::None }
    }

    pub fn preloads(&self, entries: &[&str]) -> bool {
        match &self.preload {
            Preload::Always => true,
            Preload::Never => false,
            Preload::For(named) => named.iter().any(|n| entries.contains(&n.as_str())),
        }
    }
}

impl App {
    /// Whether the application itself declares the top-level constant, which a gem's then does not replace.
    pub fn defines_root(&self, root: &str) -> bool {
        self.library_classes.iter().map(|lc| &lc.name).chain(self.models.iter().map(|m| &m.name)).any(|name| name.0.as_str() == root)
    }

    /// The stylesheets on Propshaft's load path, the gems' the app links included, by file name; empty without Propshaft.
    pub fn every_stylesheet(&self) -> Vec<String> {
        let file = |s: &String| if s.ends_with(".css") { s.clone() } else { format!("{s}.css") };
        let mut every = self.asset_tables.sheets.clone();
        if !every.is_empty() {
            let held: crate::det::HashSet<String> = every.iter().map(file).collect();
            every.extend(self.stylesheets.iter().filter(|s| !held.contains(&format!("{s}.css"))).cloned());
            every.sort_by_key(file);
        }
        every
    }

    pub(crate) fn declare_helper_methods(&mut self, names: impl IntoIterator<Item = Symbol>, declarers: &[ClassId]) {
        for name in names {
            self.helper_method_declarers.entry(name.clone()).or_default().extend(declarers.iter().cloned());
            self.view_visible_controller_methods.insert(name);
        }
    }

    /// Whether a Concern's `included do` gave `class` what `span` names. Its
    /// offsets are another file's, not to be compared with the class's own.
    pub fn in_included_block(&self, class: &ClassId, span: Span) -> bool {
        self.included_blocks.get(class).is_some_and(|blocks| blocks.iter().any(|b| b.part.contains(span)))
    }

    /// The classes of the `X = Struct.new(…)` constants the models' bodies keep.
    pub fn struct_constants_kept(&self) -> crate::det::HashSet<ClassId> {
        let structs: crate::det::HashSet<&ClassId> = self.library_classes.iter()
            .filter(|c| matches!(c.origin, Some(crate::dialect::LibraryClassOrigin::StructConstant { kept: true, .. })))
            .map(|c| &c.name)
            .collect();
        self.models.iter()
            .flat_map(|model| model.body.iter().filter_map(move |item| model.constant_as_class(item)))
            .filter(|id| structs.contains(id))
            .collect()
    }

    /// Each of the app's classes and its superclass, a leading `::`
    /// dropped. A subclass of a model with no table of its own is a
    /// library class (chatwoot's `SuperAdmin < User`, campfire's
    /// `Rooms::Open < Room`), so both lists are walked.
    pub fn class_parents(&self) -> HashMap<&str, Option<&str>> {
        fn parent(p: &Option<ClassId>) -> Option<&str> {
            p.as_ref().map(|p| p.0.as_str().trim_start_matches("::"))
        }
        let mut parents = HashMap::default();
        for (name, superclass) in self.models
            .iter()
            .map(|m| (m.name.0.as_str(), parent(&m.parent)))
            .chain(self.library_classes.iter().map(|c| (c.name.0.as_str(), parent(&c.parent))))
        {
            // A reopening without a superclass keeps the original inheritance.
            let known = parents.entry(name).or_insert(None);
            *known = superclass.or(*known);
        }
        parents
    }

    /// Drop the spare capacity ingest leaves in the unit collections.
    ///
    /// Building a tree by pushing leaves every `Vec` and `String` in it
    /// with up to twice the capacity it holds, and an app's IR is almost
    /// all such trees. A clone allocates exactly what each one holds, so
    /// each unit is replaced by its clone, one at a time: the extra memory
    /// in flight is one unit, and the result is equal to what it replaces.
    pub fn compact_units(&mut self) {
        fn compact<T: Clone>(units: &mut Vec<T>) {
            for unit in units.iter_mut() {
                *unit = unit.clone();
            }
            units.shrink_to_fit();
        }
        compact(&mut self.library_classes);
        compact(&mut self.models);
        compact(&mut self.controllers);
        compact(&mut self.views);
        compact(&mut self.test_modules);
        compact(&mut self.fixtures);
        compact(&mut self.file_programs);
    }

    pub(crate) fn model_param_key(&self, name: &str) -> String {
        let name = name.trim_start_matches("::");
        if let Some(explicit) = self.explicit_model_name(name) {
            return crate::naming::model_param_key(explicit);
        }
        let relative = self.isolated_namespaces.iter()
            .filter_map(|namespace| name.strip_prefix(namespace.as_str()).and_then(|tail| tail.strip_prefix("::")))
            .min_by_key(|tail| tail.len()).unwrap_or(name);
        crate::naming::model_param_key(relative)
    }

    /// `def self.model_name; ActiveModel::Name.new(self, nil, "Loop"); end`
    /// on a model or form/library class: Rails derives the param key from the
    /// explicit name literal (`"Loop"` -> `"loop"`) rather than the class name.
    fn explicit_model_name(&self, name: &str) -> Option<&str> {
        let mut at = Some(name);
        // Inherited too, from an abstract parent. Bounded: a class written as its own ancestor would never end.
        for _ in 0..64 {
            let class = at?;
            // Each opening of it: a class written in two places is two here.
            let models = || self.models.iter().filter(|m| m.name.0.as_str() == class);
            let openings = || self.library_classes.iter().filter(|lc| lc.name.0.as_str() == class);
            let own = models().find_map(|m| explicit_model_name_of_methods(m.methods()))
                .or_else(|| openings().find_map(|lc| explicit_model_name_of_methods(lc.methods())));
            // One this cannot read answers for the classes below it as well.
            let answers = |m: &crate::dialect::MethodDef| m.name.as_str() == "model_name" && m.receiver == crate::dialect::MethodReceiver::Class;
            if own.is_some() || models().any(|m| m.methods().any(answers)) || openings().any(|lc| lc.methods().any(answers)) {
                return own;
            }
            at = models().find_map(|m| m.parent.as_ref()).or_else(|| openings().find_map(|lc| lc.parent.as_ref())).map(|parent| parent.0.as_str());
        }
        None
    }
}

/// Extract the literal model name from a `def self.model_name; ActiveModel::Name.new(...); end`
/// method on a model or form/library class. Recognizes both the pre-lowering 3-arg Rails form
/// `ActiveModel::Name.new(self, nil, "Loop")` and the post-`lower_active_model_name` 6-arg form
/// `ActiveModel::Name.new("Loop", ...)`.
pub(crate) fn explicit_model_name_of_methods<'a>(
    methods: impl Iterator<Item = &'a crate::dialect::MethodDef>,
) -> Option<&'a str> {
    use crate::dialect::MethodReceiver;
    use crate::expr::{Expr, ExprNode, Literal};

    fn extract_literal_name(expr: &Expr) -> Option<&str> {
        match &*expr.node {
            ExprNode::Seq { exprs } => exprs.last().and_then(extract_literal_name),
            ExprNode::Return { value } => extract_literal_name(value),
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "new" =>
            {
                let ExprNode::Const { path } = &*r.node else { return None };
                let segs: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                if segs != ["ActiveModel", "Name"] {
                    return None;
                }
                match args.as_slice() {
                    [klass, ns, name]
                        if matches!(&*klass.node, ExprNode::SelfRef)
                            && matches!(&*ns.node, ExprNode::Lit { value: Literal::Nil }) =>
                    {
                        match &*name.node {
                            ExprNode::Lit { value: Literal::Str { value } } if !value.is_empty() => {
                                Some(value.as_str())
                            }
                            _ => None,
                        }
                    }
                    [name, _, _, _, _, _] => match &*name.node {
                        ExprNode::Lit { value: Literal::Str { value } } if !value.is_empty() => {
                            Some(value.as_str())
                        }
                        _ => None,
                    },
                    _ => None,
                }
            }
            _ => None,
        }
    }

    for m in methods {
        if m.receiver == MethodReceiver::Class && m.name.as_str() == "model_name" {
            if let Some(lit) = extract_literal_name(&m.body) {
                return Some(lit);
            }
        }
    }
    None
}

impl App {

    /// Module → the one non-module class that includes it, directly or
    /// through another module; absent when none or several do. A
    /// concern's methods run on its includer, and with exactly one
    /// includer that class is what `self` means in them — the analyzer
    /// types the bodies against it and `lower::class_body_new` binds a
    /// bare `new` to it. Read from the same `include` lines both the
    /// registry and the emit are built from: a model's `include X`
    /// body items, a library class's `includes`.
    pub fn sole_includer_of_modules(
        &self,
    ) -> crate::det::HashMap<crate::ident::ClassId, crate::ident::ClassId> {
        self.includers_of_modules()
            .into_iter()
            .filter_map(|(m, set)| (set.len() == 1).then(|| (m, set.into_iter().next().unwrap())))
            .collect()
    }

    /// Each library class or module → its direct `include`s across ALL of
    /// its openings, in first-seen order without repeats. A name can have
    /// several openings (a reopened class, a gem's opening of an app class,
    /// one lifted from a `Const.class_eval { def … }`), and one that
    /// includes nothing does not undo what another included.
    pub fn library_includes(&self) -> BTreeMap<ClassId, Vec<ClassId>> {
        let mut out: BTreeMap<ClassId, Vec<ClassId>> = BTreeMap::new();
        for lc in &self.library_classes {
            let includes = out.entry(lc.name.clone()).or_default();
            for id in lc.includes() {
                if !includes.contains(id) {
                    includes.push(id.clone());
                }
            }
        }
        out
    }

    /// Module → every non-module class that includes it, directly or
    /// through another module (see `sole_includer_of_modules`, which is
    /// the one-includer case of this).
    pub fn includers_of_modules(
        &self,
    ) -> crate::det::HashMap<crate::ident::ClassId, std::collections::BTreeSet<crate::ident::ClassId>> {
        use std::collections::{BTreeMap, BTreeSet};
        use crate::det::HashMap;
        let modules: BTreeSet<&crate::ident::ClassId> = self
            .library_classes
            .iter()
            .filter(|lc| lc.is_module)
            .map(|lc| &lc.name)
            .collect();
        if modules.is_empty() {
            return HashMap::default();
        }
        // Every class's DIRECT includes, modules included (for the
        // transitive walk).
        let mut direct = self.library_includes();
        for model in &self.models {
            direct.entry(model.name.clone()).or_default().extend(model_includes(model));
        }
        // Controllers include concerns too, and a module shared between
        // a controller and a channel (campfire's
        // `Authentication::SessionLookup`) has TWO includers, not the
        // one the library classes alone would show.
        for controller in &self.controllers {
            let ids = crate::analyze::controller_includes(controller);
            direct.entry(controller.name.clone()).or_default().extend(ids);
        }
        let mut includers: HashMap<crate::ident::ClassId, BTreeSet<crate::ident::ClassId>> = HashMap::default();
        for (id, includes) in &direct {
            if modules.contains(id) || includes.is_empty() {
                continue;
            }
            let mut queue = includes.clone();
            let mut seen: BTreeSet<crate::ident::ClassId> = queue.iter().cloned().collect();
            let mut qi = 0;
            while qi < queue.len() {
                let m = queue[qi].clone();
                qi += 1;
                if modules.contains(&m) {
                    includers.entry(m.clone()).or_default().insert(id.clone());
                }
                if let Some(nested) = direct.get(&m) {
                    for n in nested {
                        if seen.insert(n.clone()) {
                            queue.push(n.clone());
                        }
                    }
                }
            }
        }
        includers
    }

    /// A module that no class includes and exactly one class `extend`s
    /// (ancestry's `extend Ancestry::MaterializedPath` in the expanded
    /// `has_ancestry`): its instance methods run with that class as
    /// `self`, so they are typed as its class methods.
    pub fn sole_extender_of_modules(
        &self,
    ) -> crate::det::HashMap<crate::ident::ClassId, crate::ident::ClassId> {
        use std::collections::BTreeSet;
        use crate::det::{HashMap, HashSet};
        let modules: HashSet<&crate::ident::ClassId> =
            self.library_classes.iter().filter(|lc| lc.is_module).map(|lc| &lc.name).collect();
        let mixed = |exprs: &mut dyn Iterator<Item = &crate::expr::Expr>, mixin: &str, out: &mut Vec<crate::ident::ClassId>| {
            for expr in exprs {
                let crate::expr::ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
                if method.as_str() != mixin {
                    continue;
                }
                for arg in args {
                    if let crate::expr::ExprNode::Const { path } = &*arg.node {
                        out.push(crate::analyze::mixin_path_id(path));
                    }
                }
            }
        };
        let mut included: HashSet<crate::ident::ClassId> = HashSet::default();
        let mut extenders: HashMap<crate::ident::ClassId, BTreeSet<crate::ident::ClassId>> = HashMap::default();
        for model in &self.models {
            let mut items = model.body.iter().filter_map(|item| match item {
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => Some(expr),
                _ => None,
            });
            let mut includes = Vec::new();
            mixed(&mut items, "include", &mut includes);
            included.extend(includes);
            let mut items = model.body.iter().filter_map(|item| match item {
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => Some(expr),
                _ => None,
            });
            let mut extends = Vec::new();
            mixed(&mut items, "extend", &mut extends);
            for m in extends {
                extenders.entry(m).or_default().insert(model.name.clone());
            }
        }
        for lc in self.library_classes.iter().filter(|lc| !lc.is_module) {
            included.extend(lc.includes().cloned());
            let mut extends = Vec::new();
            mixed(&mut lc.calls(), "extend", &mut extends);
            for m in extends {
                extenders.entry(m).or_default().insert(lc.name.clone());
            }
        }
        for controller in &self.controllers {
            included.extend(crate::analyze::controller_includes(controller));
            let mut items = controller.body.iter().filter_map(|item| match item {
                crate::dialect::ControllerBodyItem::Unknown { expr, .. } => Some(expr),
                _ => None,
            });
            let mut extends = Vec::new();
            mixed(&mut items, "extend", &mut extends);
            for m in extends {
                extenders.entry(m).or_default().insert(controller.name.clone());
            }
        }
        // A module's own include counts only when something uses that module: ancestry's
        // MaterializedPath2 includes MaterializedPath, and no model takes MaterializedPath2
        let mut live: Vec<crate::ident::ClassId> = included.iter().chain(extenders.keys()).cloned().collect();
        let mut seen: HashSet<crate::ident::ClassId> = live.iter().cloned().collect();
        while let Some(id) = live.pop() {
            for lc in self.library_classes.iter().filter(|lc| lc.is_module && lc.name == id) {
                for nested in lc.includes() {
                    included.insert(nested.clone());
                    if seen.insert(nested.clone()) {
                        live.push(nested.clone());
                    }
                }
                let mut extends = Vec::new();
                mixed(&mut lc.calls(), "extend", &mut extends);
                for m in extends {
                    extenders.entry(m.clone()).or_default().insert(lc.name.clone());
                    if seen.insert(m.clone()) {
                        live.push(m);
                    }
                }
            }
        }
        extenders
            .into_iter()
            .filter(|(m, set)| modules.contains(m) && !included.contains(m) && set.len() == 1)
            .map(|(m, set)| (m, set.into_iter().next().unwrap()))
            .collect()
    }
    /// The path a span's file was read from (`sources[n - 1]`), for an app
    /// whose ingest has finished; `None` for the synthetic `FileId(0)`.
    pub fn source_path(&self, file: crate::span::FileId) -> Option<&str> {
        (file.0 as usize).checked_sub(1).and_then(|i| self.sources.get(i)).map(|s| s.path.as_str())
    }

    pub const SCHEMA_VERSION: u32 = 1;

    pub fn new() -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            migrations: Vec::new(),
            schema: Schema::default(),
            binary_assets: Vec::new(),
            i18n: Default::default(),
            i18n_table: Vec::new(),
            i18n_runtime_sites: Vec::new(),
            i18n_table_sites: Vec::new(),
            models: Vec::new(),
            library_classes: Vec::new(),
            pins_unresolved_params: false,
            sidecar_untyped: BTreeMap::new(),
            ractor_lowered: false,
            native_library_keywords: false,
            partial_rows: false,
            native_data_super_keywords: false,
            native_object_extend: false,
            file_programs: Vec::new(),
            boot_gem_entries: Vec::new(),
            controllers: Vec::new(),
            routes: RouteTable::default(),
            views: Vec::new(),
            test_modules: Vec::new(),
            test_base_runtime_includes: Vec::new(),
            fixtures: Vec::new(),
            seeds: None,
            seed_helper_spans: Vec::new(),
            boot_program: Vec::new(),
            gem_load_statements: Vec::new(),
            gem_loaded_files: Default::default(),
            boot_gem_constants: Vec::new(),
            gem_middlewares: Vec::new(),
            gem_middleware_blocks: Default::default(),
            gem_middleware_args: Default::default(),
            rack_env_writes: Default::default(),
            app_outermost_middlewares: Vec::new(),
            shard_resolver_source: None,
            config_ru_url_map: None,
            gem_middleware_refusals: Vec::new(),
            turbo_streams_tag_builder_refusals: Vec::new(),
            view_lookup_prefixes: HashMap::default(),
            mail_hooks: Default::default(),
            included_hoist_conflicts: Vec::new(),
            superclass_refusals: Vec::new(),
            current_attribute_refusals: Vec::new(),
            gem_route_gaps: Vec::new(),
            sitemap_gaps: Vec::new(),
            paperclip_attachments: Vec::new(),
            paperclip_stores: false,
            paperclip_bucket: false,
            paperclip_sources: Vec::new(),
            generated_route_helpers: Vec::new(),
            generated_route_helper_calls: Vec::new(),
            importmap: None,
            engine_importmaps: Vec::new(),
            asset_tables: AssetTables::default(),
            inertia: None,
            vite_manifest: None,
            stylesheets: Vec::new(),
            rbs_signatures: HashMap::default(),
            rbs_generic_ivars: HashMap::default(),
            rbs_spellings: HashMap::default(),
            rbs_instance_methods: HashMap::default(),
            rbs_includes: HashMap::default(),
            gem_lock: None,
            loaded_frameworks: None,
            assume_ssl_envs: Vec::new(),
            gem_boundary: Default::default(),
            extensions: Default::default(),
            excluded_constants: Vec::new(),
            spinel_int_overflow: None,
            content_helper_allowed_attributes: Vec::new(),
            content_helper_allowed_tags: Vec::new(),
            inferred_method_params: HashMap::default(),
            relation_params: Default::default(),
            helper_method_index: HashMap::default(),
            view_visible_controller_methods: BTreeSet::new(),
            helper_method_declarers: BTreeMap::new(),
            generated_helper_methods: BTreeMap::new(),
            global_id_locate_models: BTreeSet::new(),
            global_id_locate_signed_models: BTreeSet::new(),
            job_plans: Vec::new(),
            enqueues_job_instances: false,
            native_plans: Vec::new(),
            queue_adapter: None,
            jbuilder_defaults: Vec::new(),
            sidekiq_redis: SidekiqRedisConfig::default(),
            sidekiq_worker: SidekiqWorkerDefaults::default(),
            cable_redis: None,
            cable_solid: None,
            solid_cache: Vec::new(),
            solid_queue: Vec::new(),
            kaminari_limits: KaminariLimits::default(),
            attachable_unsigned_models: Vec::new(),
            pending_attachment_on_load: Vec::new(),
            load_hook_class_macros: Vec::new(),
            spent_model_macros: Vec::new(),
            load_hook_extended_macros: Vec::new(),
            load_hook_constants: Vec::new(),
            macro_includes: Vec::new(),
            expanded_macro_calls: Vec::new(),
            spliced_class_methods: Default::default(),
            time_tag_calls: Vec::new(),
            partial_local_types: HashMap::default(),
            view_ivar_types: HashMap::default(),
            html_safe_methods: BTreeSet::new(),
            html_safe_method_owners: BTreeSet::new(),
            html_safe_method_defs: BTreeSet::new(),
            html_safe_whole_defs: BTreeSet::new(),
            html_safe_twins: BTreeSet::new(),
            time_formats: BTreeMap::new(),
            date_format_names: BTreeSet::new(),
            module_mixins: Vec::new(),
            rake_tasks_source: None,
            rake_task_gaps: Vec::new(),
            initializer_filters: Vec::new(),
            initializer_defs: Vec::new(),
            gem_package_settings: Vec::new(),
            auto_source_gems: Vec::new(),
            auto_source_extenders: Vec::new(),
            file_alias_uses: Vec::new(),
            extension_gems: Vec::new(),
            initializer_response_headers: Vec::new(),
            runs_after_initialize: false,
            collection_cache_store: None,
            app_requires: Vec::new(),
            sql_functions: Vec::new(),
            database_pragmas: Vec::new(),
            storage_roots: Vec::new(),
            config_for_options: false,
            database_pragma_options: Vec::new(),
            database_timeouts: Vec::new(),
            database_pool_sizes: Vec::new(),
            databases: Vec::new(),
            model_databases: indexmap::IndexMap::new(),
            database_refusals: Vec::new(),
            database_routes: None,
            ingest_drops: Vec::new(),
            test_drops: Vec::new(),
            library_class_files: Vec::new(),
            rails_application: None,
            concern_filters: HashMap::default(),
            concern_filter_refusals: HashMap::default(),
            plain_mixins: Default::default(),
            concern_hook_modules: Default::default(),
            modelled_included_hooks: Default::default(),
            unguarded_included_hooks: Default::default(),
            graphql_types: Vec::new(),
            graphql_signatures: Vec::new(),
            class_method_factory_fallbacks: Vec::new(),
            class_method_factory_aot_attrs: Vec::new(),
            concern_spliced_actions: HashMap::default(),
            named_constants: Default::default(),
            unreachable_views: BTreeSet::new(),
            pagy: PagyConfig::default(),
            yield_specialized: Vec::new(),
            yield_originals: BTreeSet::new(),
            helper_diagnostics: None,
            unknown_association_targets: Vec::new(),
            missing_attribute_writers: Vec::new(),
            helper_modules: BTreeSet::new(),
            helper_views: Default::default(),
            concern_spliced_class_methods: HashMap::default(),
            concern_class_side_spans: crate::det::HashSet::default(),
            pruned_concern_methods: HashMap::default(),
            concern_model_items: HashMap::default(),
            concern_guarded_items: HashMap::default(),
            concern_class_attr_defaults: HashMap::default(),
            concern_prepended_items: HashMap::default(),
            concern_hook_aliases: HashMap::default(),
            concern_hook_definers: HashMap::default(),
            concern_dropped: HashMap::default(),
            included_blocks: HashMap::default(),
            concern_included_redefs: HashMap::default(),
            validates_with_guards: Vec::new(),
            current_attribute_classes: Vec::new(),
            render_edges: HashMap::default(),
            view_feeders: HashMap::default(),
            controller_resolutions: HashMap::default(),
            sources: Vec::new(),
            wrap_parameters_by_default: false,
            hidden_field_autocomplete: false,
            scopes_without_inverse: false,
            executor_around_test_case: false,
            active_job_retry_jitter: 0.0,
            yjit: Yjit::default(),
            ports_active_model_validator: false,
            each_validator_calls: Vec::new(),
            setter_macro_calls: Vec::new(),
            const_resolver: Default::default(),
            source_index_required: false,
            root: String::new(),
            app_roots: Vec::new(),
            isolated_namespaces: Vec::new(),
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod includer_guard_tests {
    use super::IncluderGuard;

    fn guard(classes: &[&str], negate: bool) -> IncluderGuard {
        IncluderGuard { classes: classes.iter().map(|c| c.to_string()).collect(), negate, asked: None }
    }

    #[test]
    fn a_root_qualified_constant_admits_only_that_class() {
        let g = guard(&["::Article"], false);
        assert!(g.admits("Article"));
        assert!(!g.admits("Billing::Article"));
        let g = guard(&["::Billing::Article"], false);
        assert!(g.admits("Billing::Article"));
        assert!(!g.admits("Article"));
        assert!(!g.admits("Shop::Billing::Article"));
        // `unless self == ::Article` keeps the namespaced includer.
        assert!(guard(&["::Article"], true).admits("Billing::Article"));
    }

    #[test]
    fn an_unqualified_constant_matches_on_segment_boundaries() {
        let g = guard(&["Article"], false);
        assert!(g.admits("Article"));
        assert!(g.admits("Billing::Article"));
        assert!(!g.admits("BillingArticle"));
    }
}

#[cfg(test)]
mod includers_of_modules_tests {
    use super::App;
    use crate::dialect::LibraryClass;
    use crate::ident::{ClassId, Symbol};

    fn opening(name: &str, is_module: bool, includes: &[&str]) -> LibraryClass {
        LibraryClass {
            is_module,
            ran: crate::class_body::ClassBody::of_includes(includes.iter().map(|n| ClassId(Symbol::from(*n))).map(crate::dialect::Include::generated)),
            ..LibraryClass::new(ClassId(Symbol::from(name)))
        }
    }

    fn id(name: &str) -> ClassId {
        ClassId(Symbol::from(name))
    }

    /// Thirty modules, each reopened twice and including the one below in both openings: each module is walked once,
    /// not once per path (2^30), and the chain is the thirty in order.
    #[test]
    fn a_module_reached_by_many_paths_is_walked_once() {
        let names: Vec<String> = (0..30).map(|i| format!("Level{i}")).collect();
        let mut classes = vec![opening(&names[0], true, &[])];
        for pair in names.windows(2) {
            classes.push(opening(&pair[1], true, &[pair[0].as_str()]));
            classes.push(opening(&pair[1], true, &[pair[0].as_str()]));
        }
        let top = id(&names[29]);
        let chain = super::include_ancestors(vec![vec![top.clone()]], &Default::default(), &classes);
        let expected: Vec<ClassId> = names.iter().rev().map(|n| id(n)).collect();
        assert_eq!(chain, expected);
        let graph = super::IncludeGraph::new(&classes);
        assert_eq!(graph.ancestors(vec![vec![top]], &Default::default()), expected);
        assert!(graph.ancestors(Vec::new(), &Default::default()).is_empty());
    }

    /// `Shared` first reached at the depth limit, where its own include of `Leaf` is cut, then included directly: the
    /// direct include still brings `Leaf`.
    #[test]
    fn a_walk_cut_at_the_depth_limit_is_not_reused_by_a_shallower_include() {
        let names: Vec<String> = (0..32).map(|i| format!("Deep{i}")).collect();
        let mut classes = vec![opening("Leaf", true, &[]), opening("Shared", true, &["Leaf"])];
        for pair in names.windows(2) {
            classes.push(opening(&pair[0], true, &[pair[1].as_str()]));
        }
        classes.push(opening(&names[31], true, &["Shared"]));
        let chain = super::include_ancestors(vec![vec![id(&names[0])], vec![id("Shared")]], &Default::default(), &classes);
        assert!(chain.contains(&id("Leaf")), "{chain:?}");
    }

    /// `C` includes `Leaf`, and a later opening of `C` that includes
    /// nothing (the one a lifted `C.class_eval { def x … }` adds) leaves
    /// `C` an includer of `Leaf`, and of `Inner` through it.
    #[test]
    fn a_later_opening_without_includes_keeps_the_class_an_includer() {
        let mut app = App::default();
        app.library_classes = vec![
            opening("Inner", true, &[]),
            opening("Leaf", true, &["Inner"]),
            opening("C", false, &["Leaf"]),
            opening("Leaf", true, &[]),
            opening("C", false, &[]),
        ];
        let includers = app.includers_of_modules();
        assert_eq!(includers.get(&id("Leaf")).map(|s| s.iter().cloned().collect::<Vec<_>>()), Some(vec![id("C")]));
        assert_eq!(includers.get(&id("Inner")).map(|s| s.iter().cloned().collect::<Vec<_>>()), Some(vec![id("C")]));
        assert_eq!(app.sole_includer_of_modules().get(&id("Leaf")), Some(&id("C")));
    }

    #[test]
    fn includes_gather_across_openings_in_first_seen_order() {
        let mut app = App::default();
        app.library_classes = vec![
            opening("C", false, &["B", "A"]),
            opening("C", false, &[]),
            opening("C", false, &["A", "D"]),
        ];
        assert_eq!(app.library_includes()[&id("C")], vec![id("B"), id("A"), id("D")]);
    }
}

/// `App::sidekiq_redis`: the app's `Sidekiq.configure_client` Redis
/// settings that the push and the worker honor, each `None` when the
/// block doesn't give it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SidekiqRedisConfig {
    pub url: Option<RedisSetting>,
    pub password: Option<RedisSetting>,
    /// `username:`, the Redis 6 ACL user. It overrides the URL's, as
    /// `password:` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<RedisSetting>,
    /// `db:`, which overrides the URL's database. An Integer literal is
    /// held as its digits; a variable is read, and checked to be an
    /// Integer, when the push first connects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db: Option<RedisSetting>,
    /// `timeout:` (or Sidekiq's `network_timeout:`), the default for the
    /// two below. Sidekiq passes 3 seconds when the app gives none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_timeout: Option<f64>,
    /// `reconnect_attempts:` as redis-client reads it: one delay, in
    /// seconds, per retry after a connection error. An Integer `n` is `n`
    /// zero delays and `false` is none. Sidekiq passes 1 when the app
    /// gives none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconnect_attempts: Option<Vec<f64>>,
}

impl SidekiqRedisConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Sidekiq 8.1.7's `RedisConnection.create` sets `timeout ||= 3`
    /// before redis-client reads it, and `network_timeout:` replaces it.
    pub const SIDEKIQ_TIMEOUT: f64 = 3.0;

    pub fn effective_connect_timeout(&self) -> f64 {
        self.connect_timeout.or(self.timeout).unwrap_or(Self::SIDEKIQ_TIMEOUT)
    }

    pub fn effective_read_timeout(&self) -> f64 {
        self.read_timeout.or(self.timeout).unwrap_or(Self::SIDEKIQ_TIMEOUT)
    }

    /// Sidekiq's `reconnect_attempts ||= 1`: one retry, without a wait.
    pub fn effective_reconnect_delays(&self) -> Vec<f64> {
        self.reconnect_attempts.clone().unwrap_or_else(|| vec![0.0])
    }
}

/// `config/cable.yml`'s production `adapter: redis` settings: where
/// broadcasts are published, and the prefix Action Cable puts on each
/// channel (`""` for none).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CableRedisConfig {
    pub url: RedisSetting,
    pub channel_prefix: String,
}

/// One environment's solid_cache store: config/cache.yml's settings of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolidCacheConfig {
    pub env: String,
    /// The SQLite file of the database it names; `None` for the app's own.
    pub database_file: Option<String>,
    pub namespace: String,
    /// -1 is no limit, here and in the next two.
    pub max_age: i64,
    pub max_size: i64,
    pub max_entries: i64,
    pub batch: i64,
}

/// Kaminari's `config.max_per_page` and `config.max_pages`, and where a model declares a limit of its own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KaminariLimits {
    /// Ruby text: a number, or an expression over ENV, which the emitted app reads as it starts.
    pub max_per_page: Option<String>,
    pub max_pages: Option<String>,
    pub declared: Vec<crate::span::Span>,
}

impl KaminariLimits {
    pub fn is_empty(&self) -> bool {
        self.max_per_page.is_none() && self.max_pages.is_none() && self.declared.is_empty()
    }
}

/// One environment's solid_queue: where its tables are, and what config/queue.yml and config/recurring.yml ask of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolidQueueConfig {
    pub env: String,
    /// The SQLite file of the database `config.solid_queue.connects_to` names; `None` for the app's own.
    pub database_file: Option<String>,
    /// config/queue.yml's workers: the queues each reads, in order, and its threads.
    pub workers: Vec<(Vec<String>, i64)>,
    /// The period and offset, in seconds, of a recurring task that runs `SolidQueue::Job.clear_finished_in_batches`.
    pub clears_finished: Option<(f64, f64)>,
    /// `config.solid_queue.preserve_finished_jobs`.
    pub preserves_finished: bool,
    /// `config.solid_queue.clear_finished_jobs_after`, in seconds.
    pub clears_after: f64,
}

/// `config/cable.yml`'s production `adapter: solid_cable` settings, as
/// solid_cable 4.1's `SolidCable::Configuration` reads them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CableSolidConfig {
    /// `connects_to: { database: { writing: <name> } }`, or `None` for
    /// the primary (`SolidCable::Record` without `connects_to`).
    pub database: Option<String>,
    /// The SQLite file that configuration names in production, resolved
    /// at ingest once config/database.yml is read (empty until then).
    pub database_file: String,
    /// Seconds between polls (`polling_interval`, default 0.1).
    pub polling_interval: f64,
    /// Seconds a message is kept (`message_retention`, default 1 day).
    pub message_retention: f64,
    /// Rows a trim deletes at once (`trim_batch_size`, default 100).
    pub trim_batch_size: i64,
    /// Whether writes trim old messages (`autotrim`, default true).
    pub autotrim: bool,
    /// Action Cable's `channel_prefix` (`""` for none).
    pub channel_prefix: String,
}

/// `config/sidekiq.yml`'s literal worker settings: each `None` (or the
/// queues empty) when the file doesn't give it in a form ingest reads.
/// A queue's weight is 0 when it has none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SidekiqWorkerDefaults {
    pub concurrency: Option<i64>,
    pub timeout: Option<i64>,
    pub queues: Vec<(String, i64)>,
    /// The retry limit for a job whose `retry` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<i64>,
    /// The dead set's trims: how many jobs it keeps, and for how long.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_max_jobs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_timeout_in_seconds: Option<i64>,
    /// The poller's interval: a fixed average, or the per-process one
    /// that is scaled by the number of Sidekiq processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_average: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_scheduled_poll_interval: Option<f64>,
}

impl SidekiqWorkerDefaults {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A Redis setting's value, in the forms ingest reads: a String literal,
/// `ENV["NAME"]`, or `ENV.fetch("NAME")` with or without a String
/// default. The emitted runtime reads the variable when it first pushes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RedisSetting {
    Literal(String),
    Env(String),
    EnvFetch { name: String, default: Option<String> },
}

/// A `validates_with` an STI subclass declares, by its call's position
/// (file id and start offset), and that subclass (`App::validates_with_guards`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatesWithGuard {
    pub file: u32,
    pub start: u32,
    pub class: String,
}

/// A gem-source file's file-level program ([`App::file_programs`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileProgram {
    /// The source file, as ingested.
    pub source: String,
    pub items: Vec<ProgramItem>,
}

/// One top-level statement of a [`FileProgram`], in source order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ProgramItem {
    /// A `class`/`module` the library-class walk carried (these names),
    /// loaded here so the statements around it run in order.
    Declared(Vec<crate::ident::ClassId>),
    /// A statement Ruby runs as the file loads.
    Statement(crate::expr::Expr),
    /// A call on a constant that the body of a module runs (liquid's `Template.register_tag('if', If)` in `module Liquid`), with the
    /// module its constants are read from. `ingest::gem_load_program` makes a `Statement` of it, or drops it.
    InBody { scope: String, call: crate::expr::Expr },
    /// `require "feature"` / `require_relative "path"`, resolved against
    /// the tree when emitted.
    Require { span: crate::span::Span, feature: String, relative: bool },
    /// Modules the file opens that this file's emitted declarations do
    /// not (a namespace that holds only autoloads, or nested modules),
    /// each as its nesting is written: `(segment, is_class)` from the
    /// outermost (`module Ak; class Client; module Schema`). Opened here,
    /// so the constant exists as the source's lines make it.
    Opened(Vec<Vec<(String, bool)>>),
    /// `autoload :Name, "feature"` in `owner`'s body (`Object` at the
    /// top level): Ruby loads the file the first time `owner::Name` is
    /// read.
    Autoload { span: crate::span::Span, owner: String, name: String, feature: String },
    /// A file-level `if`/`unless` holding declarations: its branches'
    /// items run only where Ruby runs the branch (an `elsif` is a branch
    /// in the `else` items).
    Branch {
        condition: crate::expr::Expr,
        negated: bool,
        then_items: Vec<ProgramItem>,
        else_items: Vec<ProgramItem>,
    },
    /// A statement the ingest cannot carry, reported as
    /// `file_statement_unsupported` and named when the file loads.
    NotCarried { span: crate::span::Span, message: String },
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// A support file the class ingest left out (`App::ingest_drops`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IngestDrop {
    /// The construct that failed it; the file's start when no frame
    /// noted one.
    pub span: crate::span::Span,
    pub message: String,
}

/// The modules a model's body includes, as `include X` sends it keeps
/// until the concerns are spliced.
pub(crate) fn model_includes(model: &Model) -> Vec<crate::ident::ClassId> {
    model_include_groups(model).into_iter().flatten().collect()
}

/// [`model_includes`], one group per `include` call: `include A, B` is
/// one group of two.
pub(crate) fn model_include_groups(model: &Model) -> Vec<Vec<crate::ident::ClassId>> {
    let mut groups = Vec::new();
    for item in &model.body {
        if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item
            && let crate::expr::ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node
            && method.as_str() == "include"
        {
            let ids: Vec<_> = args
                .iter()
                .filter_map(|arg| match &*arg.node {
                    crate::expr::ExprNode::Const { path } => Some(crate::analyze::mixin_path_id(path)),
                    _ => None,
                })
                .collect();
            if !ids.is_empty() {
                groups.push(ids);
            }
        }
    }
    groups
}

/// The modules a model includes, directly or through other modules, in
/// Ruby's method-lookup order: the one whose method a call finds first
/// comes first.
///
/// Built as `Module#include` builds it: the included module's ancestors
/// are walked in order with an insertion point that starts right above
/// the class. One not in the chain goes in at the point, which then moves
/// below it. One already there below the point moves the point below
/// itself, once a module has gone in (`include_modules_at`'s `c_seen`).
/// One call's arguments go in last to first, so `include A, B` looks in
/// `A`, then `B`. A module's own include calls are read the same way,
/// across all of its openings.
///
/// An `ActiveSupport::Concern` defers the concerns it includes: its
/// includer includes them first, in the order it named them, then the
/// concern itself, which it skips when it is already there. So with a
/// model including `Shared` and then `Wrapper`, a concern including
/// `Tail` and then `Shared`, Rails gives `[Wrapper, Tail, Shared]`, where
/// plain modules give `[Wrapper, Shared, Tail]`.
pub(crate) fn model_include_ancestors(
    model: &Model,
    library_classes: &[crate::dialect::LibraryClass],
) -> Vec<crate::ident::ClassId> {
    include_ancestors(model_include_groups(model), &crate::det::HashSet::default(), library_classes)
}

/// Precomputed module include graph and `ActiveSupport::Concern` set over a
/// slice of `LibraryClass`es so repeated [`include_ancestors`] queries do not
/// re-scan `library_classes` per model or class.
pub(crate) struct IncludeGraph<'a> {
    includes: crate::det::HashMap<&'a crate::ident::ClassId, Vec<Vec<crate::ident::ClassId>>>,
    concerns: crate::det::HashSet<&'a crate::ident::ClassId>,
}

impl<'a> IncludeGraph<'a> {
    pub(crate) fn new(library_classes: &'a [crate::dialect::LibraryClass]) -> Self {
        // Not the last opening's includes alone: a reopened module includes what each of its openings does.
        let mut includes: crate::det::HashMap<&'a crate::ident::ClassId, Vec<Vec<crate::ident::ClassId>>> =
            crate::det::HashMap::default();
        let mut concerns: crate::det::HashSet<&'a crate::ident::ClassId> = crate::det::HashSet::default();
        for lc in library_classes.iter().filter(|lc| lc.is_module) {
            if lc.has_includes() {
                includes.entry(&lc.name).or_default().extend(crate::ingest::app::include_statements(lc));
            }
            if extends_active_support_concern(lc) {
                concerns.insert(&lc.name);
            }
        }
        Self { includes, concerns }
    }

    pub(crate) fn model_ancestors(&self, model: &Model) -> Vec<crate::ident::ClassId> {
        self.ancestors(model_include_groups(model), &crate::det::HashSet::default())
    }

    pub(crate) fn ancestors(
        &self,
        groups: Vec<Vec<crate::ident::ClassId>>,
        inherited: &crate::det::HashSet<crate::ident::ClassId>,
    ) -> Vec<crate::ident::ClassId> {
        if groups.is_empty() || groups.iter().all(|g| g.is_empty()) {
            return Vec::new();
        }
        use crate::ident::ClassId;
        struct Modules<'g, 'a> {
            includes: &'g crate::det::HashMap<&'a ClassId, Vec<Vec<ClassId>>>,
            concerns: &'g crate::det::HashSet<&'a ClassId>,
            inherited: &'g crate::det::HashSet<ClassId>,
            // Not re-walked per edge: a module several modules include would be expanded once per path, exponentially.
            walked: std::cell::RefCell<crate::det::HashMap<ClassId, (Vec<ClassId>, Vec<ClassId>)>>,
            walking: std::cell::RefCell<crate::det::HashSet<ClassId>>,
            // Not cached when set: a walk the depth limit or a cycle cut short would lend its gap to a shallower include.
            cut: std::cell::Cell<bool>,
        }
        impl Modules<'_, '_> {
            /// A module's ancestors below it, and, for a concern, the concerns
            /// it defers to its includer.
            fn own(&self, id: &ClassId, depth: usize) -> (Vec<ClassId>, Vec<ClassId>) {
                if let Some(walked) = self.walked.borrow().get(id) {
                    return walked.clone();
                }
                let (mut chain, mut deferred) = (Vec::new(), Vec::new());
                if depth > 32 || !self.walking.borrow_mut().insert(id.clone()) {
                    self.cut.set(true);
                    return (chain, deferred);
                }
                let outer_cut = self.cut.replace(false);
                let concern = self.concerns.contains(id);
                // One call's arguments last to first, as `Module#include(*mods)` takes them.
                for n in self.includes.get(id).into_iter().flatten().flat_map(|group| group.iter().rev()) {
                    if n == id {
                        continue;
                    }
                    if concern && self.concerns.contains(n) {
                        deferred.push(n.clone());
                    } else {
                        self.include(&mut chain, n, depth + 1);
                    }
                }
                self.walking.borrow_mut().remove(id);
                if !self.cut.get() {
                    self.walked.borrow_mut().insert(id.clone(), (chain.clone(), deferred.clone()));
                }
                self.cut.set(outer_cut || self.cut.get());
                (chain, deferred)
            }

            /// `Module#include` of `m` into a chain whose own entry (the class,
            /// or the including module) sits just above index 0.
            fn include(&self, chain: &mut Vec<ClassId>, m: &ClassId, depth: usize) {
                if depth > 32 {
                    self.cut.set(true);
                    return;
                }
                let (below, deferred) = self.own(m, depth);
                if self.concerns.contains(m) {
                    if chain.contains(m) || self.inherited.contains(m) {
                        return;
                    }
                    for dep in &deferred {
                        self.include(chain, dep, depth + 1);
                    }
                }
                let mut point = 0;
                for a in std::iter::once(m.clone()).chain(below) {
                    if self.inherited.contains(&a) {
                        continue;
                    }
                    match chain.iter().position(|present| *present == a) {
                        Some(at) => {
                            if point > 0 && at >= point {
                                point = at + 1;
                            }
                        }
                        None => {
                            chain.insert(point, a);
                            point += 1;
                        }
                    }
                }
            }
        }
        let modules = Modules {
            includes: &self.includes,
            concerns: &self.concerns,
            inherited,
            walked: Default::default(),
            walking: Default::default(),
            cut: Default::default(),
        };
        let mut chain: Vec<ClassId> = Vec::new();
        for group in groups {
            for id in group.iter().rev() {
                modules.include(&mut chain, id, 0);
            }
        }
        chain
    }
}

/// [`model_include_ancestors`] for any class's include calls (one group per call), above what its superclasses
/// already hold: Ruby skips a module the superclass chain has, and a concern its includer's superclass includes.
pub(crate) fn include_ancestors(
    groups: Vec<Vec<crate::ident::ClassId>>,
    inherited: &crate::det::HashSet<crate::ident::ClassId>,
    library_classes: &[crate::dialect::LibraryClass],
) -> Vec<crate::ident::ClassId> {
    if groups.is_empty() || groups.iter().all(|g| g.is_empty()) {
        return Vec::new();
    }
    IncludeGraph::new(library_classes).ancestors(groups, inherited)
}

/// Whether a module runs `extend ActiveSupport::Concern` (or
/// `self.extend`), which the ingest keeps as one of its unmodelled calls.
pub(crate) fn extends_active_support_concern(lc: &crate::dialect::LibraryClass) -> bool {
    lc.calls().any(|call| {
        let crate::expr::ExprNode::Send { recv, method, args, block: None, .. } = &*call.node else { return false };
        if !recv.as_ref().is_none_or(|r| matches!(&*r.node, crate::expr::ExprNode::SelfRef)) {
            return false;
        }
        method.as_str() == "extend"
            && args.iter().any(|arg| {
                matches!(&*arg.node, crate::expr::ExprNode::Const { path }
                    if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).eq(["ActiveSupport", "Concern"]))
            })
    })
}

/// A class's superclasses in [`App::class_parents`], nearest first. The
/// first parent that is no app class (`ApplicationRecord`'s
/// `ActiveRecord::Base`) is the last one yielded, and a cycle ends the
/// walk instead of looping.
pub fn class_ancestors<'a>(parents: &'a HashMap<&'a str, Option<&'a str>>, class: &str) -> impl Iterator<Item = &'a str> {
    let mut seen: crate::det::HashSet<&str> = crate::det::HashSet::default();
    let mut current = parents.get(class).copied().flatten();
    std::iter::from_fn(move || {
        let name = current.filter(|name| seen.insert(name))?;
        current = parents.get(name).copied().flatten();
        Some(name)
    })
}
