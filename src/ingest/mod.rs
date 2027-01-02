//! Prism → Roundhouse IR.
//!
//! Reads Ruby source (a single file or a Rails app directory) and produces an
//! [`App`](crate::App). This is the reverse of [`crate::emit::ruby`]; together
//! they form the round-trip forcing function.
//!
//! Scope for the initial landing is the tiny-blog fixture: a single model, a
//! single controller with one action, a trivial routes file, and a schema.
//! The ingester deliberately panics on unrecognized constructs — a failed
//! ingest is a signal that the IR (or the recognizer) needs to grow.
//!
//! Organized one submodule per Rails concern: [`app`] orchestrates the
//! whole-directory walk, and [`model`], [`controller`], [`routes`],
//! [`schema`], [`view`], [`test`], [`fixture`] each handle a single source
//! type. The expression-level recursive descent lives in [`expr`]; small
//! cross-cutting Prism AST helpers live in [`util`].

mod around_callbacks;
mod after_initialize;
mod alba;
pub(crate) mod attr_readonly;
pub(crate) mod before_commit;
mod built_send;
pub(crate) mod field_error_proc;
mod conditional_permit;
mod controller_name_constants;
mod parent_changed;
mod params_filter_constants;
pub(crate) mod unreachable_views;
mod kaminari_limits;
mod kaminari_views;
mod locale_templates;
mod view_paths;
mod uncalled_helper_copies;
mod written_names;
mod pagy;
pub(crate) mod gem_package_settings;
mod graphql_ruby;
mod lexical_const;
mod guarded_include;
mod bare_form_fields;
mod collection_counters;
mod rendered_builder;
mod batch_enumerators;
mod lock_versions;
pub(crate) mod paperclip;
mod ruby_conditions;
mod filled_constants;
pub(crate) mod validates_with;
pub(crate) mod enumerable_many;
pub(crate) mod validate_block;
pub(crate) mod each_validator;
pub(crate) mod mail_delivery_classes;
pub mod mail_hooks;
pub(crate) mod mailer_callbacks;
pub(crate) mod mailer_defaults;
pub(crate) mod collection_writes;
mod belongs_to_default;
pub(crate) mod habtm;
pub(crate) mod message_translations;
pub(crate) mod has_many_hold;
pub(crate) mod has_one_write;
pub(crate) mod mailer_helpers;
pub(crate) mod class_attribute;
mod class_configuration;
pub(crate) use concern_accessors::{
    library_classes_by_name, unconsumed_class_side_hook_excluding, LibraryClassesByName,
};
mod dry_initializer;
mod dry_struct;
mod dry_types;
mod multi_json;
mod oj;
pub(crate) mod source_gems;
mod auto_source_gems;
mod extension_gem_surface;
pub mod spinel_packages;
mod aliased_includes;
mod forwardable;
mod railtie_middleware;
pub(crate) mod absence_guards;
mod gem_class_bodies;
mod liquid_filters;
mod load_calls;
mod sent_mixins;
mod stdlib_features;
pub(crate) mod source_gem_autoload;
mod metal_actions;
mod uncalled_definers;
mod job_class_lookup;
mod schema_conditions;
mod sorbet_generic_application;
mod settled_conditionals;
mod dry_monads;
mod dry_validation;
mod path_glob;
mod phlex;
mod render_gaps;
mod representable;
mod active_model_serializer;
mod active_model_serializer_08;
mod active_model_serializer_config;
mod class_arg_specialize;
mod action_cable_config;
mod recurring_commands;
pub(crate) mod recurring_schedule;
mod session_config;
pub(crate) mod alias_attribute;
pub(crate) mod database_ownership;
pub(crate) mod store_accessor;
pub(crate) mod database_yml;
mod storage_yml;
pub mod sidekiq_yml;
pub mod cable_yml;
pub(crate) mod config_for;
mod public_file_server_config;
mod action_controller_caching_config;
mod json_response_config;
mod active_job_config;
mod caches_page;
mod controller_etag;
pub(crate) mod own_serializable_hash;
mod variant_arms;
mod variant_templates;
mod rescue_from_lists;
mod autoload_setup;
mod boot_program;
mod seed_helpers;
mod engine_config;
mod engine_helpers;
mod interpolated_renders;
mod controller_csp;
pub(crate) mod simple_format_sanitize;
pub(crate) mod sitemap_config;
mod render_layout_choice;
mod response_values;
mod container_specialize;
mod controller_class_methods;
mod controller_aliases;
pub(crate) mod helper_method_scope;
mod controller_delegates;
mod active_model_conversion;
pub(crate) mod turbo_native;
mod active_model_super;
mod prepended_module;
mod queue_adapter_reader;
mod recurring_task_api;
pub(crate) use model_callbacks::is_enqueue_callback;
mod included_blocks;
mod library_concern_items;
mod hook_redefinition;
mod unreached_gem_modules;
mod gem_load_program;
mod option_merger;
pub(crate) mod puma_boot;
pub mod allow_browser;
pub mod app;
mod concern_accessors;
pub mod controller;
pub(crate) mod class_new_factory;
mod data_factory;
mod file_alias;
mod file_constant_hoist;
mod module_factory;
mod define_method_loop;
pub mod expr;
pub mod fixture;
pub(crate) mod forwarding;
pub(crate) mod controller_macro_synth;
pub(crate) mod flash_types;
pub mod impersonates;
pub mod invisible_captcha;
pub mod generated_helpers;
pub mod jbuilder;
mod jbuilder_defaults;
mod jbuilder_names;
mod solid_cache;
mod solid_queue;
mod lexical_constants;
pub mod library_class;
mod top_level_mixins;
mod const_class_eval;
mod platform_guards;
mod file_program;
pub(crate) use file_program::{normalize_source, resolve_gem_require};
pub(crate) fn source_gems_mount() -> &'static str {
    source_gems::MOUNT
}

/// A plain Ruby local/method name (`deleted_at`, `_tag`): what a macro's Symbol argument must be before it is spliced into a template.
fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
mod glob_autoload;
pub(crate) use glob_autoload::i18n_load_path_files;
pub mod channel_callbacks;
mod active_model_attributes;
pub mod current_attributes;
pub mod delegate;
mod acts_as_tenant;
mod acts_as_votable;
mod closure_tree;
mod discard;
pub(crate) mod delayed_job;
mod active_hash;
pub(crate) mod audited;
pub(crate) mod lockbox;
mod to_param_macro;
mod model_callbacks;
pub(crate) mod job_limits;
pub(crate) mod multi_constants;
mod model_delegate;
pub mod thread_mattr;
pub mod model;
mod model_reopen;
pub(crate) mod delegate_missing;
mod delegated_type;
mod app_extension_calls;
mod body_statements;
mod error_site;
mod concerning;
mod external_include;
mod included_hook_includes;
mod hook_class_attribute;
pub(crate) mod load_hooks;
pub(crate) mod loads_active_support;
pub(crate) mod inherited_accessors;
pub(crate) mod concern_order;
pub(crate) mod module_methods;
pub(crate) mod inherited_alias;
mod class_macros;
mod configured_superclass;
mod gem_hooks;
pub(crate) use gem_hooks::{held_types, method_missing_readers};
mod gem_routes;
mod exclude;
mod gem_shadowed_files;
pub(crate) mod column_accessors;
pub(crate) mod model_macros;
mod referenced_carriers;
mod concern_extends;
mod extend_splice;
mod included_extend;
pub mod on_load_reopen;
pub mod prism;
pub(crate) mod prism_api;
mod propshaft;
pub mod rbi;
pub mod rate_limit;
pub mod inertia;
pub mod initializer_ledger;
pub mod roda_app;
pub mod routes;
pub mod singleton_class;
pub(crate) mod singleton_mixins;
mod singleton_object;
mod stored_entries;
mod superclass_conflicts;
mod scenic;
pub mod schema;
pub mod sequel_migration;
pub mod sequel_model;
pub mod sorbet_sig;
pub mod sources;
pub mod spec;
pub mod type_ascription;
pub mod sql_functions;
mod partial_name_locals;
mod partial_prefixes;
mod select_aliases;
mod helper_method_delegates;
pub(crate) mod formless_fields;
pub mod structure_sql;
pub mod survey;
mod tableless_inheritance;
mod sti_validations;
mod superclass_constants;
mod with_options;
pub(crate) mod nested_attributes;
pub(crate) mod view_columns;
pub(crate) mod column_attribute_defaults;
pub mod test;
mod inherited_respond_with;
mod rack_builder;
pub(crate) mod rake_tasks;
pub mod util;
pub mod view;
pub mod vite;
pub mod current_page;
pub(crate) mod helper_overrides;
pub mod ivar_yield_helpers;
mod computed_partials;
pub(crate) mod through_source_scope;
mod yield_partials;
mod form_partial_record;
mod render_object_locals;
mod local_object_defs;
mod view_defs;
pub(crate) mod form_record_lists;
mod whole_local_assigns;
pub mod time_tag;
mod visibility;

pub use app::{ingest_app, ingest_app_from_tree, ingest_app_with_vfs};
pub use concern_accessors::{
    defer as defer_accessor_surface, defer_with as defer_accessor_surface_with,
    AccessorSurfaceCheck, DeferredAccessorSurface, ObservedAccessorSurfaces,
};
pub use puma_boot::preserve_config as preserve_puma_config;
pub use pagy::locked_before_43 as pagy_locked_before_43;
pub use pagy::locked_major as pagy_locked_major;
pub use pagy::locked_version_supported as pagy_locked_version_supported;
pub use pagy::clamp_offset as pagy_clamp_offset;
pub use pagy::floor_countless_page as pagy_floor_countless_page;

/// The construct an ActiveRecord class outside app/models is reported
/// under (`app::report_unmodelled_records`): the CLI keys its per-target
/// handling on it (#1278).
pub const UNMODELLED_RECORD: &str = "ActiveRecord model outside app/models";
pub use controller::ingest_controller;
pub use expr::ingest_expr;
pub use fixture::ingest_fixture_file;
pub use jbuilder::ingest_jbuilder;
pub use library_class::{
    classify_class_file, ingest_library_class, ingest_library_classes,
    ingest_nested_library_classes, ClassKind,
};
pub use model::ingest_model;
pub(crate) use model::{scope_tail_to_relation, NUMERIC_BOUNDS};
pub use roda_app::{ingest_roda_app_with_vfs, is_roda_app};
pub use routes::ingest_routes;
pub use schema::{
    ingest_migration, ingest_migration_with_generated_expression_dialect, ingest_schema,
    ingest_schema_with_generated_expression_dialect,
};
pub use sequel_migration::ingest_sequel_migration;
pub use sequel_model::ingest_sequel_model;
pub use structure_sql::{
    ingest_structure_sql, ingest_structure_sql_with_generated_expression_dialect,
};
pub use test::{ingest_test_file, ingest_test_files};
pub use view::ingest_view;

// Errors ----------------------------------------------------------------

#[derive(Debug)]
pub enum IngestError {
    Io(std::io::Error),
    Parse { file: String, message: String },
    Unsupported { file: String, message: String },
}

impl std::fmt::Display for IngestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Parse { file, message } => write!(f, "parse error in {file}: {message}"),
            Self::Unsupported { file, message } => {
                write!(f, "unsupported construct in {file}: {message}")
            }
        }
    }
}

impl std::error::Error for IngestError {}

/// Render the current failure before another ingest replaces its noted source site.
pub fn render_error(err: &IngestError) -> String {
    if let IngestError::Unsupported { file, message } = err
        && let Some((start, _)) = error_site::of(err)
        && let Some(line) = sources::line_at(file, start) {
        return format!("unsupported construct in {file}:{line}: {message}");
    }
    err.to_string()
}

impl From<std::io::Error> for IngestError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

type IngestResult<T> = Result<T, IngestError>;

/// An empty reopen of `Rails::Application`, which ingest fills with the
/// methods it lifts from the app's config.
pub(crate) fn rails_application_class() -> crate::dialect::LibraryClass {
    crate::dialect::LibraryClass {
        ..crate::dialect::LibraryClass::new(crate::ident::ClassId(crate::ident::Symbol::from("Rails::Application")))
    }
}
