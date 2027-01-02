//! Spinel toolchain integration test — compiles the emitted real-blog
//! tests via the spinel AOT compiler and runs the resulting native
//! binaries. Mirrors `ruby_toolchain.rs`: same emit, same 4 test
//! suites, swapped runner.
//!
//! Two differences from the Ruby toolchain test:
//!   1. `runtime/db.rb` is the FFI-backed shim (`runtime/spinel/db.rb`,
//!      module Db over libsqlite3) rather than the gem-backed sibling.
//!   2. The runner is the scaffold Makefile's `spinel-test` target,
//!      which compiles each `test/<dir>/<stem>.rb` via `$(SPINEL)` and
//!      executes the resulting binary. `$(SPINEL)` defaults to `spinel`
//!      on PATH — set the `SPINEL` env var to override.
//!
//! Marked `#[ignore]` — CI-only. Invoke:
//!
//!     cargo test --test spinel_toolchain -- --ignored --nocapture
//!
//! Prerequisites for local runs: `spinel` on PATH (or `SPINEL=...`),
//! and `libsqlite3.so` discoverable at link time (`libsqlite3-dev` on
//! Debian/Ubuntu; macOS ships it).
//!
//! Suites validated: same 4 as ruby_toolchain — article + comment
//! model tests, articles + comments controller tests. Wider coverage
//! (article_broadcasts, views suite) tracked in
//! `project_lowered_ir_gaps_for_runnability`.

#[path = "support/helper_simple_format_app.rs"]
mod helper_simple_format_app;
#[path = "spinel_toolchain/helper_simple_format.rs"]
mod helper_simple_format;
#[path = "support/layout_by_action_app.rs"]
mod layout_by_action_app;
#[path = "spinel_toolchain/layout_by_action.rs"]
mod layout_by_action;
#[path = "support/route_params_app.rs"]
mod route_params_app;
#[path = "spinel_toolchain/route_params.rs"]
mod route_params;
#[path = "support/concern_block_variables_app.rs"]
mod concern_block_variables_app;
#[path = "spinel_toolchain/concern_block_variables.rs"]
mod concern_block_variables;
#[path = "support/macro_argument_block_app.rs"]
mod macro_argument_block_app;
#[path = "support/controller_delegate_shapes_app.rs"]
mod controller_delegate_shapes_app;
#[path = "spinel_toolchain/controller_delegate_shapes.rs"]
mod controller_delegate_shapes;
#[path = "spinel_toolchain/macro_argument_block.rs"]
mod macro_argument_block;
#[path = "support/macro_names_app.rs"]
mod macro_names_app;
#[path = "spinel_toolchain/macro_names.rs"]
mod macro_names;
#[path = "support/superclass_constants_app.rs"]
mod superclass_constants_app;
#[path = "spinel_toolchain/superclass_constants.rs"]
mod superclass_constants;
#[path = "support/namespace_as_value_app.rs"]
mod namespace_as_value_app;
#[path = "spinel_toolchain/namespace_as_value.rs"]
mod namespace_as_value;
#[path = "support/relation_argument_forms_app.rs"]
mod relation_argument_forms_app;
#[path = "spinel_toolchain/relation_argument_forms.rs"]
mod relation_argument_forms;
#[path = "support/scratch.rs"]
mod scratch;
use std::path::{Path, PathBuf};
use std::process::Command;


use roundhouse::ingest::ingest_app;

#[path = "support/child_form_model_app.rs"]
mod child_form_model_app;
#[path = "spinel_toolchain/child_form_model.rs"]
mod child_form_model;
#[path = "support/formless_builder_handed_app.rs"]
mod formless_builder_handed_app;
#[path = "spinel_toolchain/formless_builder_handed.rs"]
mod formless_builder_handed;
#[path = "support/named_for_a_model_app.rs"]
mod named_for_a_model_app;
#[path = "spinel_toolchain/named_for_a_model.rs"]
mod named_for_a_model;
#[path = "support/builder_computed_partial_app.rs"]
mod builder_computed_partial_app;
#[path = "spinel_toolchain/builder_computed_partial.rs"]
mod builder_computed_partial;
#[path = "support/record_in_json_arm_app.rs"]
mod record_in_json_arm_app;
#[path = "spinel_toolchain/record_in_json_arm.rs"]
mod record_in_json_arm;
#[path = "support/numbered_fields_for_app.rs"]
mod numbered_fields_for_app;
#[path = "spinel_toolchain/numbered_fields_for.rs"]
mod numbered_fields_for;
#[path = "support/formless_fields_for_app.rs"]
mod formless_fields_for_app;
#[path = "spinel_toolchain/formless_fields_for.rs"]
mod formless_fields_for;
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/collection_check_box_values_app.rs"]
mod collection_check_box_values_app;
#[path = "spinel_toolchain/collection_check_box_values.rs"]
mod collection_check_box_values;
#[path = "support/undecided_owner_argument_app.rs"]
mod undecided_owner_argument_app;
#[path = "spinel_toolchain/undecided_owner_argument.rs"]
mod undecided_owner_argument;
#[path = "support/json_flash.rs"]
mod json_flash_contract;
#[path = "support/response_content_type.rs"]
mod response_content_type_contract;
#[path = "spinel_toolchain/response_content_type.rs"]
mod response_content_type;
#[path = "support/helper_method_params_app.rs"]
mod helper_method_params_app;
#[path = "spinel_toolchain/helper_method_params.rs"]
mod helper_method_params;
#[path = "support/rack_escape_html.rs"]
mod rack_escape_html;
#[path = "support/rack_utils_port.rs"]
mod rack_utils_port;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn rack_escape_html_runs_with_the_shared_port() {
    rack_escape_html::app().run_spinel_slim(&[], rack_escape_html::ASSERTIONS).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn rack_utils_port_runs_with_the_shared_port() {
    // Full Spinel boot so `ActionController.symbol_status_code` is compiled alongside `Rack::Utils`.
    rack_utils_port::app().run_spinel(rack_utils_port::ASSERTIONS).assert_passes();
}

#[path = "spinel_toolchain/rack_mounts.rs"]
mod rack_mounts;
#[path = "support/form_list_of_reads_app.rs"]
mod form_list_of_reads_app;
#[path = "spinel_toolchain/form_list_of_reads.rs"]
mod form_list_of_reads;
#[path = "support/time_change_usec.rs"]
mod time_change_usec_contract;
#[path = "spinel_toolchain/time_change_usec.rs"]
mod time_change_usec;
#[path = "support/comparable_view.rs"]
mod comparable_view_contract;
#[path = "spinel_toolchain/comparable_view.rs"]
mod comparable_view;
#[path = "support/option_dsl.rs"]
mod option_dsl;
#[path = "support/owner_create_app.rs"]
mod owner_create_app;
#[path = "spinel_toolchain/owner_create.rs"]
mod owner_create;
#[path = "spinel_toolchain/option_dsl.rs"]
mod option_dsl_native;
#[path = "support/string_truncate.rs"]
mod string_truncate;
#[path = "spinel_toolchain/string_truncate.rs"]
mod string_truncate_native;
#[path = "support/array_excluding.rs"]
mod array_excluding;
#[path = "spinel_toolchain/array_excluding.rs"]
mod array_excluding_native;
#[path = "support/haml_class_shortcut_merge.rs"]
mod haml_class_shortcut_merge;
#[path = "spinel_toolchain/haml_class_shortcut_merge.rs"]
mod haml_class_shortcut_merge_native;
#[path = "support/included_block_app.rs"]
mod included_block_app;
#[path = "support/accessor_without_default_app.rs"]
mod accessor_without_default_app;
#[path = "spinel_toolchain/accessor_without_default.rs"]
mod accessor_without_default;
#[path = "spinel_toolchain/included_block_statements.rs"]
mod included_block_statements;
#[path = "spinel_toolchain/lobsters_zero.rs"]
mod lobsters_zero;
#[path = "support/loaded_framework_branch_app.rs"]
mod loaded_framework_branch_app;
#[path = "spinel_toolchain/loaded_framework_branch.rs"]
mod loaded_framework_branch;
#[path = "support/sti_nested_attributes_app.rs"]
mod sti_nested_attributes_app;
#[path = "spinel_toolchain/sti_nested_attributes.rs"]
mod sti_nested_attributes;
#[path = "support/resource_defaults_app.rs"]
mod resource_defaults_app;
#[path = "spinel_toolchain/resource_defaults.rs"]
mod resource_defaults;
#[path = "support/nested_through_app.rs"]
mod nested_through_app;
#[path = "spinel_toolchain/nested_through.rs"]
mod nested_through;
#[path = "support/inherited_concern_macro_app.rs"]
mod inherited_concern_macro_app;
#[path = "spinel_toolchain/inherited_concern_macro.rs"]
mod inherited_concern_macro;
#[path = "support/alias_delegated_method_app.rs"]
mod alias_delegated_method_app;
#[path = "spinel_toolchain/alias_delegated_method.rs"]
mod alias_delegated_method;
#[path = "support/class_variable_beside_class_attribute_app.rs"]
mod class_variable_beside_class_attribute_app;
#[path = "spinel_toolchain/class_variable_beside_class_attribute.rs"]
mod class_variable_beside_class_attribute;
#[path = "support/module_conditional_constant_app.rs"]
mod module_conditional_constant_app;
#[path = "spinel_toolchain/module_conditional_constant.rs"]
mod module_conditional_constant;
#[path = "support/addressable_gem.rs"]
mod addressable_gem;
#[path = "support/params_sent_nil_app.rs"]
mod params_sent_nil_app;
#[path = "spinel_toolchain/params_sent_nil.rs"]
mod params_sent_nil;
#[path = "support/inherited_respond_with_app.rs"]
mod inherited_respond_with_app;
#[path = "spinel_toolchain/inherited_respond_with.rs"]
mod inherited_respond_with;
#[path = "support/rack_builder_app.rs"]
mod rack_builder_app;
#[path = "spinel_toolchain/rack_builder.rs"]
mod rack_builder;
#[path = "support/params_inherited_json_app.rs"]
mod params_inherited_json_app;
#[path = "spinel_toolchain/params_inherited_json.rs"]
mod params_inherited_json;
#[path = "support/params_splat_lists_app.rs"]
mod params_splat_lists_app;
#[path = "spinel_toolchain/param_value_ops.rs"]
mod param_value_ops;
#[path = "support/param_value_ops_app.rs"]
mod param_value_ops_app;
#[path = "spinel_toolchain/params_write_values.rs"]
mod params_write_values;
#[path = "support/params_write_values_app.rs"]
mod params_write_values_app;
#[path = "spinel_toolchain/attribute_defaults.rs"]
mod attribute_defaults;
#[path = "support/attribute_defaults_app.rs"]
mod attribute_defaults_app;
#[path = "spinel_toolchain/partial_name_local.rs"]
mod partial_name_local;
#[path = "support/partial_name_local_app.rs"]
mod partial_name_local_app;
#[path = "spinel_toolchain/association_string_options.rs"]
mod association_string_options;
#[path = "support/association_string_options_app.rs"]
mod association_string_options_app;
#[path = "spinel_toolchain/params_splat_lists.rs"]
mod params_splat_lists;
#[path = "support/controller_build_hash_var_app.rs"]
mod controller_build_hash_var_app;
#[path = "spinel_toolchain/controller_build_hash_var.rs"]
mod controller_build_hash_var;
#[path = "support/class_param_or_assign.rs"]
mod class_param_or_assign_app;
#[path = "spinel_toolchain/class_param_or_assign.rs"]
mod class_param_or_assign;
#[path = "support/rqrcode_gem.rs"]
mod rqrcode_gem;
#[path = "spinel_toolchain/rqrcode.rs"]
mod rqrcode;
#[path = "spinel_toolchain/block_break.rs"]
mod block_break;
#[path = "spinel_toolchain/addressable.rs"]
mod addressable;
#[path = "support/surfguard_app.rs"]
mod surfguard_app;
#[path = "spinel_toolchain/surfguard_policy.rs"]
mod surfguard_policy;
#[path = "spinel_toolchain/conditional_definitions.rs"]
mod conditional_definitions;
#[path = "support/column_attribute_default_app.rs"]
mod column_attribute_default_app;
#[path = "spinel_toolchain/column_attribute_default.rs"]
mod column_attribute_default;
#[path = "support/ordered_options_app.rs"]
mod ordered_options_app;
#[path = "spinel_toolchain/ordered_options.rs"]
mod ordered_options;
#[path = "support/range_define_loop_app.rs"]
mod range_define_loop_app;
#[path = "spinel_toolchain/range_define_loop.rs"]
mod range_define_loop;
#[path = "support/class_ext_app.rs"]
mod class_ext_app;
#[path = "spinel_toolchain/class_ext.rs"]
mod class_ext;
#[path = "support/column_dirty_affixes_app.rs"]
mod column_dirty_affixes_app;
#[path = "spinel_toolchain/column_dirty_affixes.rs"]
mod column_dirty_affixes;
#[path = "support/aasm_gem.rs"]
mod aasm_gem;
#[path = "spinel_toolchain/aasm.rs"]
mod aasm;
#[path = "support/route_redirect_location_app.rs"]
mod route_redirect_location_app;
#[path = "spinel_toolchain/route_redirect_location.rs"]
mod route_redirect_location;
#[path = "support/written_partial_names_app.rs"]
mod written_partial_names_app;
#[path = "spinel_toolchain/written_partial_names.rs"]
mod written_partial_names;
#[path = "support/field_of_many_columns_app.rs"]
mod field_of_many_columns_app;
#[path = "spinel_toolchain/field_of_many_columns.rs"]
mod field_of_many_columns;
#[path = "support/respond_to_guards_app.rs"]
mod respond_to_guards_app;
#[path = "spinel_toolchain/respond_to_guards.rs"]
mod respond_to_guards;
#[path = "support/nested_record_form_app.rs"]
mod nested_record_form_app;
#[path = "spinel_toolchain/nested_record_form.rs"]
mod nested_record_form;
#[path = "support/scopeless_form_fields_app.rs"]
mod scopeless_form_fields_app;
#[path = "spinel_toolchain/scopeless_form_fields.rs"]
mod scopeless_form_fields;
#[path = "support/importmap_nonce_app.rs"]
mod importmap_nonce_app;
#[path = "spinel_toolchain/importmap_nonce.rs"]
mod importmap_nonce;
#[path = "support/importmap_preloads_app.rs"]
mod importmap_preloads_app;
#[path = "spinel_toolchain/importmap_preloads.rs"]
mod importmap_preloads;
#[path = "support/importmap_map_app.rs"]
mod importmap_map_app;
#[path = "spinel_toolchain/importmap_map.rs"]
mod importmap_map;
#[path = "support/asset_host_app.rs"]
mod asset_host_app;
#[path = "spinel_toolchain/asset_host.rs"]
mod asset_host;
#[path = "support/jbuilder_forms_app.rs"]
mod jbuilder_forms_app;
#[path = "spinel_toolchain/jbuilder_forms.rs"]
mod jbuilder_forms;
#[path = "support/propshaft_tags_app.rs"]
mod propshaft_tags_app;
#[path = "spinel_toolchain/propshaft_tags.rs"]
mod propshaft_tags;
#[path = "spinel_toolchain/cached_times.rs"]
mod cached_times;
#[path = "support/solid_cache_app.rs"]
mod solid_cache_app;
#[path = "support/bulk_jobs_and_touch.rs"]
mod bulk_jobs_and_touch_app;
#[path = "spinel_toolchain/bulk_jobs_and_touch.rs"]
mod bulk_jobs_and_touch;
#[path = "support/solid_queue_store_app.rs"]
mod solid_queue_store_app;
#[path = "spinel_toolchain/solid_cache.rs"]
mod solid_cache;
#[path = "spinel_toolchain/solid_queue_store.rs"]
mod solid_queue_store;
#[path = "support/command_argument_parens_app.rs"]
mod command_argument_parens_app;
#[path = "spinel_toolchain/command_argument_parens.rs"]
mod command_argument_parens;
#[path = "support/helper_returned_tags_app.rs"]
mod helper_returned_tags_app;
#[path = "support/format_variant_to_param_app.rs"]
mod format_variant_to_param_app;
#[path = "spinel_toolchain/format_variant_to_param.rs"]
mod format_variant_to_param;
#[path = "support/foreign_type_app.rs"]
mod foreign_type_app;
#[path = "spinel_toolchain/foreign_type.rs"]
mod foreign_type;
#[path = "support/bang_finders_app.rs"]
mod bang_finders_app;
#[path = "spinel_toolchain/bang_finders.rs"]
mod bang_finders;
#[path = "spinel_toolchain/helper_returned_tags.rs"]
mod helper_returned_tags;
#[path = "support/extension_gem_package_app.rs"]
mod extension_gem_package_app;
#[path = "support/sql_views_app.rs"]
mod sql_views_app;
#[path = "spinel_toolchain/sql_views.rs"]
mod sql_views;
#[path = "support/touch_saved_changes_app.rs"]
mod touch_saved_changes_app;
#[path = "spinel_toolchain/increment_touch.rs"]
mod increment_touch;
#[path = "support/increment_touch_app.rs"]
mod increment_touch_app;
#[path = "spinel_toolchain/pluck_rows.rs"]
mod pluck_rows;
#[path = "support/pluck_rows_app.rs"]
mod pluck_rows_app;
#[path = "spinel_toolchain/touch_saved_changes.rs"]
mod touch_saved_changes;
#[path = "support/run_callbacks_app.rs"]
mod run_callbacks_app;
#[path = "spinel_toolchain/run_callbacks.rs"]
mod run_callbacks;
#[path = "support/raise_undefined_app.rs"]
mod raise_undefined_app;
#[path = "spinel_toolchain/raise_undefined.rs"]
mod raise_undefined;
#[path = "support/nil_range_app.rs"]
mod nil_range_app;
#[path = "spinel_toolchain/nil_range.rs"]
mod nil_range;
#[path = "support/response_body_writer_app.rs"]
mod response_body_writer_app;
#[path = "spinel_toolchain/response_body_writer.rs"]
mod response_body_writer;
#[path = "support/delayed_job_app.rs"]
mod delayed_job_app;
#[path = "spinel_toolchain/delayed_job.rs"]
mod delayed_job;
#[path = "support/audited_app.rs"]
mod audited_app;
#[path = "spinel_toolchain/audited.rs"]
mod audited;
#[path = "support/lockbox_app.rs"]
mod lockbox_app;
#[path = "spinel_toolchain/lockbox.rs"]
mod lockbox;
#[path = "support/csv_parse_app.rs"]
mod csv_parse_app;
#[path = "spinel_toolchain/csv_parse.rs"]
mod csv_parse;
#[path = "support/date_ago_app.rs"]
mod date_ago_app;
#[path = "support/shop_labels_app.rs"]
mod shop_labels_app;
#[path = "spinel_toolchain/shop_labels.rs"]
mod shop_labels;
#[path = "spinel_toolchain/date_ago.rs"]
mod date_ago;
#[path = "support/find_or_create_scopes_app.rs"]
mod find_or_create_scopes_app;
#[path = "spinel_toolchain/find_or_create_scopes.rs"]
mod find_or_create_scopes;
#[path = "support/faker_shape_gem.rs"]
mod faker_shape_gem;
#[path = "spinel_toolchain/faker_shape_gem.rs"]
mod faker_shape_gem_test;
#[path = "spinel_toolchain/extension_gem_package.rs"]
mod extension_gem_package;
#[path = "support/singleton_url_options_app.rs"]
mod singleton_url_options_app;
#[path = "spinel_toolchain/singleton_url_options.rs"]
mod singleton_url_options;
#[path = "support/layout_controller_name_app.rs"]
mod layout_controller_name_app;
#[path = "spinel_toolchain/layout_controller_name.rs"]
mod layout_controller_name;
#[path = "support/rfc822_zone_app.rs"]
mod rfc822_zone_app;
#[path = "spinel_toolchain/rfc822_zone.rs"]
mod rfc822_zone;
#[path = "support/json_held_values_app.rs"]
mod json_held_values_app;
#[path = "spinel_toolchain/json_held_values.rs"]
mod json_held_values;
#[path = "support/core_method_gaps_app.rs"]
mod core_method_gaps_app;
#[path = "spinel_toolchain/core_method_gaps.rs"]
mod core_method_gaps;
#[path = "support/helper_super_tag_app.rs"]
mod helper_super_tag_app;
#[path = "spinel_toolchain/i18n_runtime_keys.rs"]
mod i18n_runtime_keys;
#[path = "support/i18n_runtime_keys_app.rs"]
mod i18n_runtime_keys_app;
#[path = "spinel_toolchain/helper_super_tag.rs"]
mod helper_super_tag;
#[path = "support/json_update_columns_app.rs"]
mod json_update_columns_app;
#[path = "spinel_toolchain/json_update_columns.rs"]
mod json_update_columns;
#[path = "support/json_changed_in_place_app.rs"]
mod json_changed_in_place_app;
#[path = "spinel_toolchain/json_changed_in_place.rs"]
mod json_changed_in_place;
#[path = "support/webauthn_lib.rs"]
mod webauthn_lib;
#[path = "spinel_toolchain/webauthn_native.rs"]
mod webauthn_native;
#[path = "support/duration_calendar_app.rs"]
mod duration_calendar_app;
#[path = "spinel_toolchain/duration_calendar.rs"]
mod duration_calendar;
#[path = "support/core_ext_calendar_app.rs"]
mod core_ext_calendar_app;
#[path = "spinel_toolchain/core_ext_calendar.rs"]
mod core_ext_calendar;
#[path = "support/core_ext_calls_app.rs"]
mod core_ext_calls_app;
#[path = "spinel_toolchain/core_ext_calls.rs"]
mod core_ext_calls;
#[path = "support/belongs_to_builders_app.rs"]
mod belongs_to_builders_app;
#[path = "spinel_toolchain/belongs_to_builders.rs"]
mod belongs_to_builders;
#[path = "support/guarded_calls_app.rs"]
mod guarded_calls_app;
#[path = "spinel_toolchain/guarded_calls.rs"]
mod guarded_calls;
#[path = "support/grouped_collection_select_app.rs"]
mod grouped_collection_select_app;
#[path = "spinel_toolchain/grouped_collection_select.rs"]
mod grouped_collection_select;
#[path = "support/view_defs_app.rs"]
mod view_defs_app;
#[path = "spinel_toolchain/view_defs.rs"]
mod view_defs;
#[path = "support/prepended_form_app.rs"]
mod prepended_form_app;
#[path = "support/closure_tree_app.rs"]
mod closure_tree_app;
#[path = "spinel_toolchain/closure_tree.rs"]
mod closure_tree;
#[path = "spinel_toolchain/prepended_form.rs"]
mod prepended_form;
#[path = "support/date_from_parts_app.rs"]
mod date_from_parts_app;
#[path = "spinel_toolchain/date_from_parts.rs"]
mod date_from_parts;
#[path = "support/local_object_defs_app.rs"]
mod local_object_defs_app;
#[path = "spinel_toolchain/local_object_defs.rs"]
mod local_object_defs;
#[path = "support/form_choice_fields_app.rs"]
mod form_choice_fields_app;
#[path = "spinel_toolchain/form_choice_fields.rs"]
mod form_choice_fields;
#[path = "support/association_in_form_list_app.rs"]
mod association_in_form_list_app;
#[path = "spinel_toolchain/association_in_form_list.rs"]
mod association_in_form_list;
#[path = "support/temporal_fields_app.rs"]
mod temporal_fields_app;
#[path = "spinel_toolchain/temporal_fields.rs"]
mod temporal_fields;
#[path = "support/json_separators_app.rs"]
mod json_separators_app;
#[path = "spinel_toolchain/json_separators.rs"]
mod json_separators;
#[path = "support/to_json_escapes_app.rs"]
mod to_json_escapes_app;
#[path = "spinel_toolchain/to_json_escapes.rs"]
mod to_json_escapes;
#[path = "support/model_markup_app.rs"]
mod model_markup_app;
#[path = "spinel_toolchain/model_markup.rs"]
mod model_markup;
#[path = "support/data_attribute_app.rs"]
mod data_attribute_app;
#[path = "spinel_toolchain/data_attribute_values.rs"]
mod data_attribute_values;
#[path = "support/current_page_in_helper_app.rs"]
mod current_page_in_helper_app;
#[path = "spinel_toolchain/current_page_in_helper.rs"]
mod current_page_in_helper;
#[path = "support/helper_escaping_app.rs"]
mod helper_escaping_app;
#[path = "spinel_toolchain/helper_escaping.rs"]
mod helper_escaping;
#[path = "support/view_component_gem.rs"]
mod view_component_gem;
#[path = "spinel_toolchain/view_component.rs"]
mod view_component;
#[path = "support/class_attribute.rs"]
mod class_attribute;
#[path = "support/service_params_class.rs"]
mod service_params_class;
#[path = "support/model_method_gaps_app.rs"]
mod model_method_gaps_app;
#[path = "spinel_toolchain/model_method_gaps.rs"]
mod model_method_gaps;
#[path = "support/class_configuration.rs"]
mod class_configuration;
#[path = "support/class_body_calls.rs"]
mod class_body_calls_contract;
#[path = "support/class_new_self_subclass_factory_app.rs"]
mod class_new_self_subclass_factory_app;
#[path = "spinel_toolchain/class_new_self_subclass_factory.rs"]
mod class_new_self_subclass_factory;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn ordinary_class_body_calls_run_natively() {
    class_body_calls_contract::settings_overlay()
        .run_spinel_with_rbs(class_body_calls_contract::ASSERTIONS)
        .assert_passes();
}
#[path = "support/link_and_form_methods_app.rs"]
mod link_and_form_methods_app;
#[path = "spinel_toolchain/link_and_form_methods.rs"]
mod link_and_form_methods;
#[path = "support/select_pairs_required_app.rs"]
mod select_pairs_required_app;
#[path = "support/rails_cache_entries_app.rs"]
mod rails_cache_entries_app;
#[path = "spinel_toolchain/rails_cache_entries.rs"]
mod rails_cache_entries;
#[path = "support/habtm_app.rs"]
mod habtm_app;
#[path = "spinel_toolchain/habtm.rs"]
mod habtm;
#[path = "support/condition_forms_app.rs"]
mod condition_forms_app;
#[path = "spinel_toolchain/condition_forms.rs"]
mod condition_forms;
#[path = "support/collection_writes_app.rs"]
mod collection_writes_app;
#[path = "spinel_toolchain/collection_writes.rs"]
mod collection_writes;
#[path = "support/sti_belongs_to_app.rs"]
mod sti_belongs_to_app;
#[path = "spinel_toolchain/sti_belongs_to.rs"]
mod sti_belongs_to;
#[path = "support/sti_field_names_app.rs"]
mod sti_field_names_app;
#[path = "spinel_toolchain/sti_field_names.rs"]
mod sti_field_names;
#[path = "support/message_translations_app.rs"]
mod message_translations_app;
#[path = "spinel_toolchain/message_translations.rs"]
mod message_translations;
#[path = "support/relation_loaded_app.rs"]
mod relation_loaded_app;
#[path = "spinel_toolchain/relation_loaded.rs"]
mod relation_loaded;
#[path = "support/relation_merge_app.rs"]
mod relation_merge_app;
#[path = "spinel_toolchain/relation_merge.rs"]
mod relation_merge;
#[path = "support/in_order_of_app.rs"]
mod in_order_of_app;
#[path = "spinel_toolchain/in_order_of.rs"]
mod in_order_of;
#[path = "support/own_serializable_hash_app.rs"]
mod own_serializable_hash_app;
#[path = "spinel_toolchain/own_serializable_hash.rs"]
mod own_serializable_hash;
#[path = "support/attribute_present_app.rs"]
mod attribute_present_app;
#[path = "spinel_toolchain/attribute_present.rs"]
mod attribute_present;
#[path = "support/has_one_replace_app.rs"]
mod has_one_replace_app;
#[path = "spinel_toolchain/has_one_replace.rs"]
mod has_one_replace;
#[path = "support/association_reader_override_app.rs"]
mod association_reader_override_app;
#[path = "spinel_toolchain/association_reader_override.rs"]
mod association_reader_override;
#[path = "support/find_by_sql_app.rs"]
mod find_by_sql_app;
#[path = "spinel_toolchain/find_by_sql.rs"]
mod find_by_sql;
#[path = "support/belongs_to_default_app.rs"]
mod belongs_to_default_app;
#[path = "spinel_toolchain/belongs_to_default.rs"]
mod belongs_to_default;
#[path = "support/account_errors_app.rs"]
mod account_errors_app;
#[path = "spinel_toolchain/account_errors.rs"]
mod account_errors;
#[path = "support/autosave_order_app.rs"]
mod autosave_order_app;
#[path = "spinel_toolchain/autosave_order.rs"]
mod autosave_order;
#[path = "support/time_zone_readers_app.rs"]
mod time_zone_readers_app;
#[path = "spinel_toolchain/time_zone_readers.rs"]
mod time_zone_readers;
#[path = "support/slot_text_app.rs"]
mod slot_text_app;
#[path = "spinel_toolchain/slot_text.rs"]
mod slot_text;
#[path = "support/enum_values_app.rs"]
mod enum_values_app;
#[path = "spinel_toolchain/enum_values.rs"]
mod enum_values;
#[path = "support/relation_queries_app.rs"]
mod relation_queries_app;
#[path = "spinel_toolchain/relation_queries.rs"]
mod relation_queries;
#[path = "support/active_model_validation_app.rs"]
mod active_model_validation_app;
#[path = "spinel_toolchain/active_model_validation.rs"]
mod active_model_validation;
#[path = "support/time_current_zone_app.rs"]
mod time_current_zone_app;
#[path = "spinel_toolchain/time_current_zone.rs"]
mod time_current_zone;
#[path = "spinel_toolchain/select_pairs_required.rs"]
mod select_pairs_required;
#[path = "support/dry_initializer.rs"]
mod dry_initializer;
#[path = "support/data_factory.rs"]
mod data_factory;
#[path = "support/data_record_siblings.rs"]
mod data_record_siblings_contract;
#[path = "spinel_toolchain/data_record_siblings.rs"]
mod data_record_siblings;
#[path = "support/database_routes.rs"]
mod database_routes_contract;
#[path = "spinel_toolchain/database_routes.rs"]
mod database_routes;
#[path = "support/relation_fork.rs"]
mod relation_fork_contract;
#[path = "spinel_toolchain/relation_fork.rs"]
mod relation_fork;
#[path = "support/dry_struct.rs"]
mod dry_struct;
#[path = "support/dry_validation.rs"]
mod dry_validation;
#[path = "spinel_toolchain/dup_after_initialize.rs"]
mod dup_after_initialize;
#[path = "support/dup_after_initialize_app.rs"]
mod dup_after_initialize_app;
#[path = "support/dry_monads.rs"]
mod dry_monads;
#[path = "support/bind_record_id_app.rs"]
mod bind_record_id_app;
#[path = "spinel_toolchain/bind_record_id.rs"]
mod bind_record_id;
#[path = "support/polymorphic_condition_values_app.rs"]
mod polymorphic_condition_values_app;
#[path = "spinel_toolchain/polymorphic_condition_values.rs"]
mod polymorphic_condition_values;
#[path = "support/where_polymorphic_record_app.rs"]
mod where_polymorphic_record_app;
#[path = "spinel_toolchain/where_polymorphic_record.rs"]
mod where_polymorphic_record;
#[path = "support/rails_root_join.rs"]
mod rails_root_join;
#[path = "support/cable_allowed_origins.rs"]
mod cable_allowed_origins_contract;
#[path = "spinel_toolchain/cable_allowed_origins.rs"]
mod cable_allowed_origins;
#[path = "support/public_file_server_headers.rs"]
mod public_file_server_headers_contract;
#[path = "spinel_toolchain/public_file_server_headers.rs"]
mod public_file_server_headers;
#[path = "support/previewer_open_tempfile_app.rs"]
mod previewer_open_tempfile_app;
#[path = "spinel_toolchain/previewer_open_tempfile.rs"]
mod previewer_open_tempfile;
#[path = "support/puma_boot.rs"]
mod puma_boot_contract;
#[path = "support/cable_actions.rs"]
mod cable_actions_contract;
#[path = "spinel_toolchain/cable_actions.rs"]
mod cable_actions;
#[path = "support/cable_broadcast_json.rs"]
mod cable_broadcast_json_contract;
#[path = "support/cable_transmit.rs"]
mod cable_transmit_contract;
#[path = "support/active_model_conversion.rs"]
mod active_model_conversion_contract;
#[path = "spinel_toolchain/active_model_conversion.rs"]
mod active_model_conversion;
#[path = "support/partial_named_name.rs"]
mod partial_named_name_contract;
#[path = "spinel_toolchain/partial_named_name.rs"]
mod partial_named_name;
#[path = "support/named_segments.rs"]
mod named_segments_contract;
#[path = "spinel_toolchain/named_segments.rs"]
mod named_segments;
#[path = "support/controller_turbo_streams.rs"]
mod controller_turbo_streams_contract;
#[path = "spinel_toolchain/controller_turbo_streams.rs"]
mod controller_turbo_streams;
#[path = "support/turbo_counts.rs"]
mod turbo_counts_contract;
#[path = "spinel_toolchain/turbo_counts.rs"]
mod turbo_counts;
#[path = "support/view_test_calls.rs"]
mod view_test_calls_contract;
#[path = "spinel_toolchain/view_test_calls.rs"]
mod view_test_calls;
#[path = "support/turbo_view_helpers.rs"]
mod turbo_view_helpers_contract;
#[path = "spinel_toolchain/turbo_view_helpers.rs"]
mod turbo_view_helpers;
#[path = "support/turbo_target_escape.rs"]
mod turbo_target_escape_contract;
#[path = "spinel_toolchain/turbo_target_escape.rs"]
mod turbo_target_escape;
#[path = "support/test_bodies.rs"]
mod test_bodies_contract;
#[path = "spinel_toolchain/test_bodies.rs"]
mod test_bodies;
#[path = "support/test_creates.rs"]
mod test_creates_contract;
#[path = "spinel_toolchain/test_creates.rs"]
mod test_creates;
#[path = "support/broadcasts_declared.rs"]
mod broadcasts_declared_contract;
#[path = "spinel_toolchain/broadcasts_declared.rs"]
mod broadcasts_declared;
#[path = "support/scoped_groups_app.rs"]
mod scoped_groups_app;
#[path = "spinel_toolchain/scoped_groups.rs"]
mod scoped_groups;
#[path = "support/turbo_forms.rs"]
mod turbo_forms_contract;
#[path = "spinel_toolchain/turbo_forms.rs"]
mod turbo_forms;
#[path = "support/turbo_native.rs"]
mod turbo_native_contract;
#[path = "spinel_toolchain/turbo_native.rs"]
mod turbo_native;
#[path = "support/turbo_suppress.rs"]
mod turbo_suppress_contract;
#[path = "spinel_toolchain/turbo_suppress.rs"]
mod turbo_suppress;
#[path = "support/turbo_sender.rs"]
mod turbo_sender_contract;
#[path = "spinel_toolchain/turbo_action_helper.rs"]
mod turbo_action_helper;
#[path = "spinel_toolchain/turbo_sender.rs"]
mod turbo_sender;
#[path = "spinel_toolchain/cable_transmit.rs"]
mod cable_transmit;
#[path = "spinel_toolchain/cable_broadcast_json.rs"]
mod cable_broadcast_json;
#[path = "support/encrypted_session_cookie.rs"]
mod encrypted_session_cookie_contract;
#[path = "spinel_toolchain/encrypted_session_cookie.rs"]
mod encrypted_session_cookie;
#[path = "support/hash_enumerator_with_index.rs"]
mod hash_enumerator_with_index_contract;
#[path = "spinel_toolchain/hash_enumerator_with_index.rs"]
mod hash_enumerator_with_index;
#[path = "support/optional_block_param_yield.rs"]
mod optional_block_param_yield_contract;
#[path = "spinel_toolchain/optional_block_param_yield.rs"]
mod optional_block_param_yield;
#[path = "support/param_selector_send.rs"]
mod param_selector_send_contract;
#[path = "spinel_toolchain/param_selector_send.rs"]
mod param_selector_send;
#[path = "support/validates_computed_constants.rs"]
mod validates_computed_constants_contract;
#[path = "spinel_toolchain/validates_computed_constants.rs"]
mod validates_computed_constants;
#[path = "support/each_with_index.rs"]
mod each_with_index_contract;
#[path = "spinel_toolchain/each_with_index.rs"]
mod each_with_index;
#[path = "support/index_with.rs"]
mod index_with_contract;
#[path = "support/interpolated_constantize_app.rs"]
mod interpolated_constantize_app;
#[path = "support/constantize_anywhere_app.rs"]
mod constantize_anywhere_app;
#[path = "spinel_toolchain/constantize_anywhere.rs"]
mod constantize_anywhere;
#[path = "support/local_assigns_app.rs"]
mod local_assigns_app;
#[path = "spinel_toolchain/local_assigns.rs"]
mod local_assigns;
#[path = "spinel_toolchain/interpolated_constantize.rs"]
mod interpolated_constantize;
#[path = "support/controller_reader_overrides_app.rs"]
mod controller_reader_overrides_app;
#[path = "spinel_toolchain/controller_reader_overrides.rs"]
mod controller_reader_overrides;
#[path = "support/names_by_action_app.rs"]
mod names_by_action_app;
#[path = "spinel_toolchain/names_by_action.rs"]
mod names_by_action;
#[path = "support/built_predicate_send_app.rs"]
mod built_predicate_send_app;
#[path = "spinel_toolchain/built_predicate_send.rs"]
mod built_predicate_send;
#[path = "support/built_accessor_send_app.rs"]
mod built_accessor_send_app;
#[path = "spinel_toolchain/built_accessor_send.rs"]
mod built_accessor_send;
#[path = "support/built_send_subclass_app.rs"]
mod built_send_subclass_app;
#[path = "spinel_toolchain/built_send_subclass.rs"]
mod built_send_subclass;
#[path = "spinel_toolchain/index_with.rs"]
mod index_with;
#[path = "support/format_arms_app.rs"]
mod format_arms_app;
#[path = "spinel_toolchain/format_arms.rs"]
mod format_arms;
#[path = "support/controller_url_for_app.rs"]
mod controller_url_for_app;
#[path = "spinel_toolchain/controller_url_for.rs"]
mod controller_url_for;
#[path = "support/redirect_options_app.rs"]
mod redirect_options_app;
#[path = "spinel_toolchain/redirect_options.rs"]
mod redirect_options;
#[path = "support/redirect_back_host_app.rs"]
mod redirect_back_host_app;
#[path = "spinel_toolchain/redirect_back_host.rs"]
mod redirect_back_host;
#[path = "support/send_data_filename.rs"]
mod send_data_filename_contract;
#[path = "spinel_toolchain/send_data_filename.rs"]
mod send_data_filename;
#[path = "support/vary_accept.rs"]
mod vary_accept_contract;
#[path = "spinel_toolchain/vary_accept.rs"]
mod vary_accept;
#[path = "support/respond_to_nested.rs"]
mod respond_to_nested_contract;
#[path = "spinel_toolchain/respond_to_nested.rs"]
mod respond_to_nested;
#[path = "support/erb_template.rs"]
mod erb_template_contract;
#[path = "support/bare_permit.rs"]
mod bare_permit_contract;
#[path = "support/data_paths.rs"]
mod data_paths_contract;
#[path = "support/errors_by_name_app.rs"]
mod errors_by_name_app;
#[path = "spinel_toolchain/errors_by_name.rs"]
mod errors_by_name;
#[path = "support/eager_load_filter.rs"]
mod eager_load_filter_contract;
#[path = "spinel_toolchain/erb_template.rs"]
mod erb_template;
#[path = "support/anonymous_keywords.rs"]
mod anonymous_keywords;
#[path = "support/lambda_signatures.rs"]
mod lambda_signatures_contract;
#[path = "spinel_toolchain/lambda_signatures.rs"]
mod lambda_signatures;
#[path = "support/native_http.rs"]
mod native_http;
#[path = "spinel_toolchain/action_controller_head.rs"]
mod action_controller_head;
#[path = "support/conditional_get.rs"]
mod conditional_get_contract;
#[path = "spinel_toolchain/conditional_get.rs"]
mod conditional_get;
#[path = "support/controller_layouts.rs"]
mod controller_layouts_contract;
#[path = "spinel_toolchain/controller_layouts.rs"]
mod controller_layouts;
#[path = "spinel_toolchain/response_headers.rs"]
mod response_headers;
#[path = "spinel_toolchain/action_dispatch_request_put.rs"]
mod action_dispatch_request_put;
#[path = "spinel_toolchain/action_mailer_smtp.rs"]
mod action_mailer_smtp;
#[path = "support/action_mailer_smtp_app.rs"]
mod action_mailer_smtp_app;
#[path = "spinel_toolchain/mail_hooks.rs"]
mod mail_hooks;
#[path = "support/mail_hooks_app.rs"]
mod mail_hooks_app;
#[path = "spinel_toolchain/cache_store_name.rs"]
mod cache_store_name;
#[path = "support/cache_store_name_app.rs"]
mod cache_store_name_app;
#[path = "spinel_toolchain/after_commit_on_list.rs"]
mod after_commit_on_list;
#[path = "support/after_commit_on_list_app.rs"]
mod after_commit_on_list_app;
#[path = "spinel_toolchain/decimal_scale.rs"]
mod decimal_scale;
#[path = "support/bigdecimal_methods_app.rs"]
mod bigdecimal_methods_app;
#[path = "spinel_toolchain/bigdecimal_methods.rs"]
mod bigdecimal_methods;
#[path = "support/decimal_scale_app.rs"]
mod decimal_scale_app;
#[path = "spinel_toolchain/attributes_writer.rs"]
mod attributes_writer;
#[path = "support/attributes_writer_app.rs"]
mod attributes_writer_app;
#[path = "spinel_toolchain/after_rollback.rs"]
mod after_rollback;
#[path = "support/after_rollback_app.rs"]
mod after_rollback_app;
#[path = "spinel_toolchain/db_migrate.rs"]
mod db_migrate;
#[path = "spinel_toolchain/strong_params.rs"]
mod strong_params;
#[path = "spinel_toolchain/params_wrapper.rs"]
mod params_wrapper;
#[path = "spinel_toolchain/json_request_values.rs"]
mod json_request_values;
#[path = "spinel_toolchain/chunked_body.rs"]
mod chunked_body;
#[path = "spinel_toolchain/multipart_file_parts.rs"]
mod multipart_file_parts;
#[path = "support/default_format_dispatch.rs"]
mod default_format_dispatch;
#[path = "spinel_toolchain/route_default_format.rs"]
mod route_default_format;
#[path = "support/route_files_as_drawn_app.rs"]
mod route_files_as_drawn_app;
#[path = "spinel_toolchain/route_files_as_drawn.rs"]
mod route_files_as_drawn;
#[path = "support/route_files.rs"]
mod route_files_contract;
#[path = "support/field_named_at_render_app.rs"]
mod field_named_at_render_app;
#[path = "support/nested_save_retry_app.rs"]
mod nested_save_retry_app;
#[path = "spinel_toolchain/nested_save_retry.rs"]
mod nested_save_retry;
#[path = "spinel_toolchain/field_named_at_render.rs"]
mod field_named_at_render;
#[path = "support/render_strings_app.rs"]
mod render_strings_app;
#[path = "spinel_toolchain/render_strings.rs"]
mod render_strings;
#[path = "support/public_error_pages_app.rs"]
mod public_error_pages_app;
#[path = "spinel_toolchain/public_error_pages.rs"]
mod public_error_pages;
#[path = "support/freshness_app.rs"]
mod freshness_app;
#[path = "spinel_toolchain/freshness.rs"]
mod freshness;
#[path = "spinel_toolchain/route_files.rs"]
mod route_files;
#[path = "support/route_request_defaults.rs"]
mod route_request_defaults_contract;
#[path = "spinel_toolchain/route_request_defaults.rs"]
mod route_request_defaults;
#[path = "support/after_initialize_boot.rs"]
mod after_initialize_boot_contract;
#[path = "spinel_toolchain/after_initialize_boot.rs"]
mod after_initialize_boot;
#[path = "support/json_params.rs"]
mod json_params_contract;
#[path = "spinel_toolchain/json_params.rs"]
mod json_params;
#[path = "support/unsaved_id_present_app.rs"]
mod unsaved_id_present_app;
#[path = "spinel_toolchain/unsaved_id_present.rs"]
mod unsaved_id_present;
#[path = "support/io_process_constants.rs"]
mod io_process_constants_contract;
#[path = "spinel_toolchain/io_process_constants.rs"]
mod io_process_constants;
#[path = "support/backticks.rs"]
mod backticks_contract;
#[path = "spinel_toolchain/backticks.rs"]
mod backticks;
#[path = "support/string_setbyte.rs"]
mod string_setbyte_contract;
#[path = "spinel_toolchain/string_setbyte.rs"]
mod string_setbyte;
#[path = "support/string_remove.rs"]
mod string_remove;
#[path = "spinel_toolchain/string_remove.rs"]
mod string_remove_native;
#[path = "support/class_side_default.rs"]
mod class_side_default_contract;
#[path = "spinel_toolchain/class_side_default.rs"]
mod class_side_default;
#[path = "support/hash_write_through_reader.rs"]
mod hash_write_through_reader_contract;
#[path = "spinel_toolchain/hash_write_through_reader.rs"]
mod hash_write_through_reader;
#[path = "support/app_class_registry.rs"]
mod app_class_registry_contract;
#[path = "spinel_toolchain/app_class_registry.rs"]
mod app_class_registry;
#[path = "spinel_toolchain/action_text_sanitize.rs"]
mod action_text_sanitize;
#[path = "support/sqlite3_batch_transaction.rs"]
mod sqlite3_batch_transaction_contract;
#[path = "spinel_toolchain/sqlite3_batch_transaction.rs"]
mod sqlite3_batch_transaction;
#[path = "support/update_all_sql_literal.rs"]
mod update_all_sql_literal_contract;
#[path = "support/bulk_write_row_selection_app.rs"]
mod bulk_write_row_selection_app;
#[path = "spinel_toolchain/bulk_write_row_selection.rs"]
mod bulk_write_row_selection;
#[path = "spinel_toolchain/update_all_sql_literal.rs"]
mod update_all_sql_literal;
#[path = "support/campfire_caches.rs"]
mod campfire_caches_contract;
#[path = "spinel_toolchain/campfire_caches.rs"]
mod campfire_caches;
#[path = "spinel_toolchain/ordinalize.rs"]
mod ordinalize;
#[path = "support/preload_scope_order_app.rs"]
mod preload_scope_order_app;
#[path = "spinel_toolchain/preload_scope_order.rs"]
mod preload_scope_order;
#[path = "spinel_toolchain/params_helper_no_permit.rs"]
mod params_helper_no_permit;
#[path = "spinel_toolchain/rails_parity.rs"]
mod rails_parity;
#[path = "spinel_toolchain/api_parity_round3.rs"]
mod api_parity_round3;
#[path = "spinel_toolchain/api_parity_round4.rs"]
mod api_parity_round4;
#[path = "spinel_toolchain/server_binding.rs"]
mod server_binding;
#[path = "spinel_toolchain/unix_listener.rs"]
mod unix_listener;
#[path = "support/request_id_runtime.rs"]
mod request_id_runtime_contract;
#[path = "spinel_toolchain/request_id_runtime.rs"]
mod request_id_runtime;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn spinel_bundle_build() {
    let (Some(collected), Some(out)) =
        (std::env::var_os("RH_SPINEL_BUNDLE_COLLECT"), std::env::var_os("RH_SPINEL_BUNDLE_OUT"))
    else {
        return;
    };
    emit_and_run::bundle::build_all(std::path::Path::new(&collected), std::path::Path::new(&out));
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn spinel_bundle_plan() {
    let (Some(collected), Some(out)) =
        (std::env::var_os("RH_SPINEL_BUNDLE_COLLECT"), std::env::var_os("RH_SPINEL_BUNDLE_PLAN"))
    else {
        return;
    };
    emit_and_run::bundle::plan(std::path::Path::new(&collected), std::path::Path::new(&out));
}

/// Compile and execute the shared custom Data factory contract with Spinel;
/// successful Ruby emission alone does not establish native target support.
#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn custom_data_factories_run_natively() {
    let run = emit_and_run::real_blog()
        .write("app/services/factory_examples.rb", data_factory::CUSTOM_DECLARATIONS)
        .run_spinel_slim(&[], data_factory::CUSTOM_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("custom Data factory contract passed"));
}
#[path = "support/stdlib_rnp.rs"]
mod stdlib_rnp_contract;
#[path = "spinel_toolchain/stdlib_rnp.rs"]
mod stdlib_rnp;
#[path = "support/representable_decorator.rs"]
mod representable_decorator;
#[path = "spinel_toolchain/representable.rs"]
mod representable;
#[path = "support/for_loops.rs"]
mod for_loops_contract;
#[path = "spinel_toolchain/for_loops.rs"]
mod for_loops;
#[path = "support/block_macros.rs"]
mod block_macros_contract;
#[path = "spinel_toolchain/block_macros.rs"]
mod block_macros;
#[path = "support/stdlib_scan_zlib.rs"]
mod stdlib_scan_zlib_contract;
#[path = "spinel_toolchain/stdlib_scan_zlib.rs"]
mod stdlib_scan_zlib;
#[path = "support/stdlib_rexml_include.rs"]
mod stdlib_rexml_include_contract;
#[path = "spinel_toolchain/stdlib_rexml_include.rs"]
mod stdlib_rexml_include;
#[path = "support/argument_packets_spinel.rs"]
mod argument_packets_spinel;
#[path = "spinel_toolchain/argument_packets.rs"]
mod argument_packets;
#[path = "support/around_callbacks_app.rs"]
mod around_callbacks_app;
#[path = "spinel_toolchain/around_callbacks.rs"]
mod around_callbacks;
#[path = "support/untyped_argument_app.rs"]
mod untyped_argument_app;
#[path = "spinel_toolchain/untyped_argument.rs"]
mod untyped_argument;
#[path = "support/marked_labels_app.rs"]
mod marked_labels_app;
#[path = "spinel_toolchain/marked_labels.rs"]
mod marked_labels;
#[path = "support/record_index_by_string_app.rs"]
mod record_index_by_string_app;
#[path = "spinel_toolchain/record_index_by_string.rs"]
mod record_index_by_string;
#[path = "support/untyped_query_option_app.rs"]
mod untyped_query_option_app;
#[path = "spinel_toolchain/untyped_query_option.rs"]
mod untyped_query_option;
#[path = "support/forwarded_untyped_param_app.rs"]
mod forwarded_untyped_param_app;
#[path = "spinel_toolchain/forwarded_untyped_param.rs"]
mod forwarded_untyped_param;
#[path = "support/gem_reopen_source.rs"]
mod gem_reopen_source_contract;
#[path = "spinel_toolchain/gem_reopen_source.rs"]
mod gem_reopen_source;
#[path = "support/gem_nested_once.rs"]
mod gem_nested_once_contract;
#[path = "spinel_toolchain/gem_nested_once.rs"]
mod gem_nested_once;
#[path = "support/relation_extremes_app.rs"]
mod relation_extremes_app;
#[path = "spinel_toolchain/relation_extremes.rs"]
mod relation_extremes;
#[path = "support/fields_for_partial_app.rs"]
mod fields_for_partial_app;
#[path = "spinel_toolchain/fields_for_partial.rs"]
mod fields_for_partial;
#[path = "support/param_collections_app.rs"]
mod param_collections_app;
#[path = "spinel_toolchain/param_collections.rs"]
mod param_collections;
#[path = "support/rails_nilable_receivers_app.rs"]
mod rails_nilable_receivers_app;
#[path = "spinel_toolchain/rails_nilable_receivers.rs"]
mod rails_nilable_receivers;
#[path = "support/zoned_datetime_input_app.rs"]
mod zoned_datetime_input_app;
#[path = "spinel_toolchain/zoned_datetime_input.rs"]
mod zoned_datetime_input;
#[path = "support/clock_columns_app.rs"]
mod clock_columns_app;
#[path = "spinel_toolchain/clock_columns.rs"]
mod clock_columns;
#[path = "support/bigint_string_app.rs"]
mod bigint_string_app;
#[path = "spinel_toolchain/bigint_string.rs"]
mod bigint_string;
#[path = "support/inline_batch_walks_app.rs"]
mod inline_batch_walks_app;
#[path = "spinel_toolchain/inline_batch_walks.rs"]
mod inline_batch_walks;
#[path = "support/has_many_find_or_create_bang_app.rs"]
mod has_many_find_or_create_bang_app;
#[path = "spinel_toolchain/has_many_find_or_create_bang.rs"]
mod has_many_find_or_create_bang;
#[path = "support/destroyed_record_save_app.rs"]
mod destroyed_record_save_app;
#[path = "spinel_toolchain/destroyed_record_save.rs"]
mod destroyed_record_save;
#[path = "support/has_many_through_writes_app.rs"]
mod has_many_through_writes_app;
#[path = "spinel_toolchain/has_many_waiting_records.rs"]
mod has_many_waiting_records;
#[path = "support/has_many_waiting_records_app.rs"]
mod has_many_waiting_records_app;
#[path = "spinel_toolchain/has_many_through_writes.rs"]
mod has_many_through_writes;
#[path = "support/has_many_list_owners_app.rs"]
mod has_many_list_owners_app;
#[path = "spinel_toolchain/has_many_list_owners.rs"]
mod has_many_list_owners;
#[path = "support/has_many_direct_writes_app.rs"]
mod has_many_direct_writes_app;
#[path = "spinel_toolchain/has_many_direct_writes.rs"]
mod has_many_direct_writes;
#[path = "support/rich_text_markup_app.rs"]
mod rich_text_markup_app;
#[path = "spinel_toolchain/rich_text_markup.rs"]
mod rich_text_markup;
#[path = "support/string_in_time_zone_app.rs"]
mod string_in_time_zone_app;
#[path = "spinel_toolchain/string_in_time_zone.rs"]
mod string_in_time_zone;
#[path = "support/inserted_rows_result_app.rs"]
mod inserted_rows_result_app;
#[path = "spinel_toolchain/inserted_rows_result.rs"]
mod inserted_rows_result;
#[path = "support/stdlib_singleton.rs"]
mod stdlib_singleton_contract;
#[path = "support/inherited_class_queries.rs"]
mod inherited_class_queries_app;
#[path = "spinel_toolchain/inherited_class_queries.rs"]
mod inherited_class_queries;
#[path = "spinel_toolchain/sti_has_many.rs"]
mod sti_has_many;
#[path = "support/sti_repeated_app.rs"]
mod sti_repeated_app;
#[path = "spinel_toolchain/sti_repeated.rs"]
mod sti_repeated;
#[path = "support/route_forms_app.rs"]
mod route_forms_app;
#[path = "spinel_toolchain/route_forms.rs"]
mod route_forms;
#[path = "support/sti_has_many_app.rs"]
mod sti_has_many_app;
#[path = "spinel_toolchain/select_alias_forms.rs"]
mod select_alias_forms;
#[path = "support/select_alias_forms_app.rs"]
mod select_alias_forms_app;
#[path = "spinel_toolchain/class_side_delegate.rs"]
mod class_side_delegate;
#[path = "support/class_side_delegate_app.rs"]
mod class_side_delegate_app;
#[path = "spinel_toolchain/array_answering_scope.rs"]
mod array_answering_scope;
#[path = "support/array_answering_scope_app.rs"]
mod array_answering_scope_app;
#[path = "spinel_toolchain/relation_update.rs"]
mod relation_update;
#[path = "support/relation_update_app.rs"]
mod relation_update_app;
#[path = "spinel_toolchain/nested_hidden_id.rs"]
mod nested_hidden_id;
#[path = "support/nested_hidden_id_app.rs"]
mod nested_hidden_id_app;
#[path = "spinel_toolchain/view_captured_local.rs"]
mod view_captured_local;
#[path = "support/view_captured_local_app.rs"]
mod view_captured_local_app;
#[path = "spinel_toolchain/sti_subclass_associations.rs"]
mod sti_subclass_associations;
#[path = "support/paginate_array_app.rs"]
mod paginate_array_app;
#[path = "spinel_toolchain/paginate_array.rs"]
mod paginate_array;
#[path = "support/paginate_limits_app.rs"]
mod paginate_limits_app;
#[path = "spinel_toolchain/paginate_limits.rs"]
mod paginate_limits;
#[path = "support/turbo_frame_splat_app.rs"]
mod turbo_frame_splat_app;
#[path = "spinel_toolchain/turbo_frame_splat.rs"]
mod turbo_frame_splat;
#[path = "support/render_value_app.rs"]
mod render_value_app;
#[path = "spinel_toolchain/render_value.rs"]
mod render_value;
#[path = "support/bare_form_fields_app.rs"]
mod bare_form_fields_app;
#[path = "spinel_toolchain/bare_form_fields.rs"]
mod bare_form_fields;
#[path = "support/rendered_builder_app.rs"]
mod rendered_builder_app;
#[path = "spinel_toolchain/rendered_builder.rs"]
mod rendered_builder;
#[path = "support/option_marks_app.rs"]
mod option_marks_app;
#[path = "spinel_toolchain/option_marks.rs"]
mod option_marks;
#[path = "support/collection_counter_app.rs"]
mod collection_counter_app;
#[path = "spinel_toolchain/collection_counter.rs"]
mod collection_counter;
#[path = "support/sti_with_options_app.rs"]
mod sti_with_options_app;
#[path = "spinel_toolchain/sti_with_options.rs"]
mod sti_with_options;
#[path = "support/sti_subclass_associations_app.rs"]
mod sti_subclass_associations_app;
#[path = "spinel_toolchain/stdlib_singleton.rs"]
mod stdlib_singleton;
#[path = "support/format_js_app.rs"]
mod format_js_app;
#[path = "spinel_toolchain/format_js.rs"]
mod format_js;
#[path = "support/job_literal_defaults_app.rs"]
mod job_literal_defaults_app;
#[path = "spinel_toolchain/job_literal_defaults.rs"]
mod job_literal_defaults;
#[path = "support/mutable_literals.rs"]
mod mutable_literals_contract;
#[path = "spinel_toolchain/mutable_literals.rs"]
mod mutable_literals;
#[path = "support/time_select_app.rs"]
mod time_select_app;
#[path = "spinel_toolchain/time_select.rs"]
mod time_select;
#[path = "support/auto_source_gem.rs"]
mod auto_source_gem_contract;
#[path = "spinel_toolchain/auto_source_gem.rs"]
mod auto_source_gem;
#[path = "support/gem_autoload_helper.rs"]
mod gem_autoload_helper_contract;
#[path = "spinel_toolchain/gem_autoload_helper.rs"]
mod gem_autoload_helper;
#[path = "support/gem_requires_gem.rs"]
mod gem_requires_gem_contract;
#[path = "spinel_toolchain/gem_requires_gem.rs"]
mod gem_requires_gem;
#[path = "support/gem_method_require.rs"]
mod gem_method_require_contract;
#[path = "spinel_toolchain/gem_method_require.rs"]
mod gem_method_require;
#[path = "support/block_arg_conditional.rs"]
mod block_arg_conditional_contract;
#[path = "spinel_toolchain/block_arg_conditional.rs"]
mod block_arg_conditional;
#[path = "support/untyped_calendar.rs"]
mod untyped_calendar_contract;
#[path = "spinel_toolchain/untyped_calendar.rs"]
mod untyped_calendar;
#[path = "support/enumerable_mixin.rs"]
mod enumerable_mixin_contract;
#[path = "spinel_toolchain/enumerable_mixin.rs"]
mod enumerable_mixin;
#[path = "support/enum_where_runtime_cast.rs"]
mod enum_where_runtime_cast_contract;
#[path = "spinel_toolchain/enum_where_runtime_cast.rs"]
mod enum_where_runtime_cast;
#[path = "support/file_level_struct.rs"]
mod file_level_struct_contract;
#[path = "spinel_toolchain/file_level_struct.rs"]
mod file_level_struct;
#[path = "support/constant_only_files.rs"]
mod constant_only_files_contract;
#[path = "spinel_toolchain/constant_only_files.rs"]
mod constant_only_files;
#[path = "support/concern_class_side.rs"]
mod concern_class_side_contract;
#[path = "spinel_toolchain/concern_class_side.rs"]
mod concern_class_side;
#[path = "support/inclusion_live_list.rs"]
mod inclusion_live_list_contract;
#[path = "spinel_toolchain/inclusion_live_list.rs"]
mod inclusion_live_list;
#[path = "support/template_locals_values.rs"]
mod template_locals_values_contract;
#[path = "spinel_toolchain/template_locals_values.rs"]
mod template_locals_values;
#[path = "support/library_concern_included_include.rs"]
mod library_concern_included_include_contract;
#[path = "spinel_toolchain/library_concern_included_include.rs"]
mod library_concern_included_include;
#[path = "support/route_helper_options_hash_app.rs"]
mod route_helper_options_hash_app;
#[path = "spinel_toolchain/route_helper_options_hash.rs"]
mod route_helper_options_hash;
#[path = "support/concern_define_loop.rs"]
mod concern_define_loop_contract;
#[path = "spinel_toolchain/concern_define_loop.rs"]
mod concern_define_loop;
#[path = "support/serializable_resource_scope_app.rs"]
mod serializable_resource_scope_app;
#[path = "spinel_toolchain/serializable_resource_scope.rs"]
mod serializable_resource_scope;
#[path = "support/serializable_resource_answers_app.rs"]
mod serializable_resource_answers_app;
#[path = "spinel_toolchain/serializable_resource_answers.rs"]
mod serializable_resource_answers;
#[path = "support/active_model_serializer.rs"]
mod active_model_serializer_app;
#[path = "spinel_toolchain/active_model_serializer.rs"]
mod active_model_serializer;
#[path = "support/insert_all_check.rs"]
mod insert_all_check_contract;
#[path = "spinel_toolchain/insert_all_check.rs"]
mod insert_all_check;

/// The native counterpart of the generic emitted-Ruby regression test.
#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn anonymous_keyword_forwarding_runs_natively() {
    let run = emit_and_run::real_blog()
        .write(
            "app/services/keyword_forwarder.rb",
            anonymous_keywords::SOURCE,
        )
        .run_spinel_slim(&[], anonymous_keywords::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("anonymous keyword forwarding contract passed"));
    let emitted = std::fs::read_to_string(run.emitted.join("app/models/keyword_forwarder.rb"))
        .expect("emitted keyword forwarding class");
    assert!(emitted.contains("class KeywordForwarder"), "{emitted}");
    assert!(emitted.contains("request(kind: :get, path: path, **)"), "{emitted}");
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn active_support_many_block_and_squish_bang_run_natively() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/active_support_probe.rb",
            r#"class ActiveSupportProbe
  def self.many_matches
    seen = []
    zero = [1, 2, 3].many? { |n| n > 9 }
    one = [1, 2, 3].many? { |n| n == 2 }
    multiple = [1, 2, 3, 4].many? { |n| seen << n; n > 1 }
    [zero, one, multiple, seen.length]
  end

  def self.squish_bang
    text = "\u00a0foo\u2003bar\u2028".dup
    text.squish!
  end
end
"#,
        )
        .run_spinel_slim(
            &["runtime/active_support_ext"],
            r#"raise "many? block zero/one/multiple or short circuit failed" unless ActiveSupportProbe.many_matches == [false, false, true, 3]
raise "squish! did not match Unicode whitespace semantics" unless ActiveSupportProbe.squish_bang == "foo bar"
puts "ActiveSupport core extensions native passed"
"#,
        );
    run.assert_passes();
    assert!(run.stdout.contains("ActiveSupport core extensions native passed"));
}

#[path = "support/engine_mount.rs"]
mod engine_mount;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn literal_isolated_engine_mount_dispatches_on_native_http() {
    engine_mount::spinel_http_witness();
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn finite_concern_class_configuration_runs_natively() {
    let run = class_configuration::overlay().run_spinel(class_configuration::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("finite class configuration contract passed"));
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_empty_finite_concern_class_configuration_runs_natively() {
    let run = class_configuration::empty_overlay().run_spinel(class_configuration::EMPTY_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("finite class configuration contract passed"));
}

/// The native half of `emit_and_run::dry_initializer_classes_run_lowered`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn dry_initializer_classes_run_lowered_natively() {
    let run = dry_initializer::overlay().run_spinel(dry_initializer::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("dry-initializer contract passed"));
}

/// The native half of `emit_and_run::dry_struct_classes_run_lowered`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn dry_struct_classes_run_lowered_natively() {
    let run = dry_struct::overlay()
        .run_spinel(&format!("{}\n{}", dry_struct::ASSERTIONS, dry_struct::STAMP_ASSERTIONS));
    run.assert_passes();
    assert!(run.stdout.contains("dry-struct contract passed"));
    assert!(run.stdout.contains("dry-struct stamp contract passed"));
}

/// The native half of `emit_and_run::concern_class_attribute_macros_run_at_class_load`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn concern_class_attribute_macros_run_at_class_load_natively() {
    let run = class_attribute::overlay().run_spinel(class_attribute::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("class_attribute contract passed"));
}

/// The native half of `emit_and_run::a_class_a_macro_makes_from_its_block_runs`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_class_a_macro_makes_from_its_block_runs_natively() {
    let run = service_params_class::overlay().run_spinel(service_params_class::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("service params contract passed"));
}

/// The native half of `emit_and_run::concern_class_attribute_set_to_nil_is_not_unset`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn concern_class_attribute_set_to_nil_is_not_unset_natively() {
    let run = class_attribute::nil_overlay().run_spinel(class_attribute::NIL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("class_attribute nil contract passed"));
}

/// The native half of `emit_and_run::rails_root_join_takes_any_number_of_parts`:
/// the fixtures never call `join` with more than one part, so no other
/// Spinel lane compiles the variadic `Rails::AppPath#join`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn rails_root_join_takes_any_number_of_parts_natively() {
    let run = rails_root_join::overlay().run_spinel(rails_root_join::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("Rails.root.join contract passed"));
}

/// The native half of `rails_health_check::the_rails_health_check_answers_up`:
/// `/up` routes to the synthesized `Rails::HealthController`, which
/// compiles and answers the green page. The `instantiate_controller`
/// arm of `main.rb` is checked as text.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn the_rails_health_check_answers_up_natively() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"up\" => \"rails/health#show\", as: :rails_health_check\n",
        )
        .run_spinel(r#"
routed = false
RouteTable.table.each do |route|
  routed = true if route.verb == "GET" && route.pattern == "/up" && route.controller == :rails__health && route.action == :show
end
raise "no GET /up route to rails_health#show" unless routed
c = Rails::HealthController.new
c.process_action(:show)
raise "status #{c.status}" unless c.status == 200
raise "body #{c.body}" unless c.body == "<!DOCTYPE html><html><body style=\"background-color: green\"></body></html>"
puts "rails health contract passed"
"#);
    run.assert_passes();
    assert!(run.stdout.contains("rails health contract passed"));
    let main = std::fs::read_to_string(run.emitted.join("main.rb")).expect("main.rb");
    assert!(main.contains("when :rails__health then Rails::HealthController.new"), "{main}");
}

fn scratch_dir(tag: &str) -> PathBuf {
    scratch::dir(&format!("roundhouse-spinel-{tag}"))
}

fn copy_tree(src: &Path, dst: &Path) {
    if src.is_dir() {
        std::fs::create_dir_all(dst).expect("mkdir");
        for entry in std::fs::read_dir(src).expect("readdir") {
            let entry = entry.expect("entry");
            copy_tree(&entry.path(), &dst.join(entry.file_name()));
        }
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).expect("mkdir parent");
        }
        std::fs::copy(src, dst).expect("copy file");
    }
}

/// Build the scratch project: the REAL spinel base file set, exactly as
/// `project::spinel_files` assembles it before `spin_shape`.
///
/// This used to hand-copy an enumerated list of runtime files on top of
/// the scaffold. Its own comment called that "a FOURTH registration
/// point for a new runtime file" and predicted the failure mode — "a
/// miss shows up as `cannot load such file` from spinel rather than
/// from anything the unit tests reach" — which is exactly how it broke
/// once `test/test_helper.rb` started requiring `main.rb` (whose chain
/// is complete). Deleted in favour of the set that ships.
fn generate_project(fixture: &Path, scratch: &Path) {
    std::fs::create_dir_all(scratch).expect("create scratch");

    let mut app = ingest_app(fixture).expect("ingest");
    // The shipped tree is built from the post-analyze lowered IR, as `roundhouse --target spinel` builds it
    roundhouse::session::analyze_and_lower(&mut app);
    let files = roundhouse::project::spinel_base_files(&app, fixture).expect("spinel base files");
    roundhouse::project::write_to_dir(&files, scratch).expect("write spinel tree");

    // The framework runtime's OWN tests (broadcasts/cgi_io + the
    // integration/views/models/tools subdirs) are a harness concern, not
    // something an app archive ships — overlay them so this job keeps
    // covering them alongside the app's emitted suite.
    copy_tree(Path::new("runtime/spinel/test"), &scratch.join("test"));

    // …but not that tree's `test_helper.rb`: the shipped tree already
    // carries the per-app rendered one (`render_test_helper`), and the
    // source copy is the blog-shaped stand-in it exists to replace.
    for (path, content) in &files {
        if path == "test/test_helper.rb" {
            std::fs::write(scratch.join("test/test_helper.rb"), content)
                .expect("restore rendered test_helper");
        }
    }
}

#[test]
#[ignore]
fn real_blog_spinel_tests_pass() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog");
    generate_project(fixture, &scratch);

    if std::env::var_os("RH_SPINEL_BUNDLE_COLLECT").is_some() {
        panic!("spinel bundle collect: not bundled");
    }
    // Not `make spinel-test` on PRs and pushes: it compiles the whole runtime once per test file, four times the
    // lane's longest test; Full validation (ROUNDHOUSE_SPINEL_SLIM=0) still builds each file alone, as the tree ships.
    let (target, files) = if std::env::var("ROUNDHOUSE_SPINEL_SLIM").is_ok_and(|v| v == "0") {
        ("spinel-test".to_string(), 0)
    } else {
        let makefile = std::fs::read_to_string(scratch.join("Makefile")).expect("read Makefile");
        let tests: Vec<&str> = makefile
            .split("SPINEL_TESTS := \\\n")
            .nth(1)
            .expect("Makefile lists SPINEL_TESTS")
            .lines()
            .map(|l| l.trim().trim_end_matches('\\').trim())
            .take_while(|l| !l.is_empty())
            .collect();
        assert!(tests.len() > 1, "SPINEL_TESTS: {tests:?}");
        let requires: String = tests
            .iter()
            .map(|t| format!("require_relative {:?}\n", t.trim_start_matches("test/")))
            .collect();
        std::fs::write(scratch.join("test/all_spinel_tests.rb"), requires).expect("write test/all_spinel_tests.rb");
        ("build/test/all_spinel_tests".to_string(), tests.len())
    };
    let output = Command::new("make")
        .arg(&target)
        .current_dir(&scratch)
        .output()
        .expect("spawn make");
    assert!(
        output.status.success(),
        "make {target} failed\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    if files > 0 {
        let run = Command::new(scratch.join(&target)).current_dir(&scratch).output().expect("run the suite");
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(
            run.status.success(),
            "{target} failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        // Every file's driver ran: one all-green line each.
        assert_eq!(stdout.matches(" tests passed").count(), files, "{stdout}");
    }
}

/// Exercise the shipped CLI/spin package, not the pre-spin_shape test overlay.
#[test]
#[ignore = "requires spin and spinel on PATH plus SQLite/jemalloc development libraries"]
fn identical_cli_emission_reuses_native_build_but_changed_ruby_rebuilds() {
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn snapshot(root: &Path, dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(snapshot(root, &path));
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    (
                        fs::read(&path).unwrap(),
                        fs::metadata(&path).unwrap().modified().unwrap(),
                    ),
                );
            }
        }
        files
    }

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let scratch = scratch_dir(&format!("repeat-{}-{unique}", std::process::id()));
    let fixture = scratch.join("source");
    let dest = scratch.join("output");
    copy_tree(roundhouse::fixtures::real_blog(), &fixture);
    fs::write(fixture.join("public/freshness.bin"), [0xff, 0x00, 0x80]).unwrap();
    let emit = || {
        let output = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", "spinel"])
            .arg(&fixture)
            .arg("-o")
            .arg(&dest)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "strict emit failed: {stderr}");
        stderr
    };
    if std::env::var_os("RH_SPINEL_BUNDLE_COLLECT").is_some() {
        panic!("spinel bundle collect: not bundled");
    }
    let build = || {
        let output = Command::new("spin")
            .args(["build", "blog"])
            .current_dir(&dest)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "spin build failed:\n{stdout}\n{stderr}"
        );
        eprintln!("{stdout}{stderr}");
        (stdout, stderr)
    };

    let first_emit = emit();
    let generated = snapshot(&dest, &dest);
    assert!(generated.contains_key(Path::new("spin.toml")));
    assert!(
        generated
            .keys()
            .any(|p| p.extension().is_some_and(|e| e == "rbs"))
    );
    assert_eq!(
        generated[Path::new("public/freshness.bin")].0,
        [0xff, 0x00, 0x80]
    );
    assert!(
        first_emit.contains(&format!("emitted {} files", generated.len())),
        "{first_emit}"
    );
    let (stdout, stderr) = build();
    assert!(stdout.contains("build blog\n"), "{stdout}");
    assert!(
        stderr.contains("bin/blog.rb -> "),
        "compiler invocation missing: {stderr}"
    );
    let executable = dest.join("build/bin/blog");
    let built_at = fs::metadata(&executable).unwrap().modified().unwrap();

    // Spinel compares integer seconds with a strict >. Waiting makes the
    // old unconditional writer reliably invalidate the already built binary.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(emit(), first_emit);
    let repeated = snapshot(&dest, &dest);
    for (path, expected) in &generated {
        assert_eq!(&repeated[path], expected, "{}", path.display());
    }
    let (stdout, stderr) = build();
    assert!(stdout.contains("build blog (up to date)"), "{stdout}");
    assert!(
        !stderr.contains("bin/blog.rb -> "),
        "unexpected compiler invocation: {stderr}"
    );
    assert_eq!(
        fs::metadata(&executable).unwrap().modified().unwrap(),
        built_at
    );

    std::thread::sleep(Duration::from_secs(2));
    let source = fixture.join("app/controllers/articles_controller.rb");
    let before = fs::read_to_string(&source).unwrap();
    let after = before.replace(
        "Article was successfully created.",
        "Article was successfully changed.",
    );
    assert_ne!(
        before, after,
        "fixture no longer contains the mutation literal"
    );
    fs::write(source, after).unwrap();
    emit();
    let ruby = Path::new("app/controllers/articles_controller.rb");
    let changed = fs::read(dest.join(ruby)).unwrap();
    assert_ne!(
        changed, generated[ruby].0,
        "source change must reach generated Ruby"
    );
    assert!(String::from_utf8_lossy(&changed).contains("Article was successfully changed."));
    assert_eq!(
        fs::metadata(dest.join("spin.toml"))
            .unwrap()
            .modified()
            .unwrap(),
        generated[Path::new("spin.toml")].1
    );
    let (stdout, stderr) = build();
    assert!(stdout.contains("build blog\n"), "{stdout}");
    assert!(
        stderr.contains("bin/blog.rb -> "),
        "changed Ruby did not invoke compiler: {stderr}"
    );
    assert!(fs::metadata(&executable).unwrap().modified().unwrap() > built_at);
    fs::remove_dir_all(scratch).unwrap();
}

/// The native half of `emit_and_run::dry_validation_contracts_run_lowered`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn dry_validation_contracts_run_lowered_natively() {
    let run = dry_validation::overlay().run_spinel(&dry_validation::assertions());
    run.assert_passes();
    assert!(run.stdout.contains("dry-validation contract passed"));
}

/// The native half of `emit_and_run::dry_monads_results_run_lowered`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn dry_monads_results_run_lowered_natively() {
    let run = dry_monads::overlay().run_spinel(&dry_monads::assertions());
    run.assert_passes();
    assert!(run.stdout.contains("dry-monads contract passed"));
}

/// The native half of `emit_and_run::oj_under_mimic_json_runs_as_json`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn oj_under_mimic_json_runs_as_json_natively() {
    let run = emit_and_run::real_blog()
        .write("config/initializers/oj.rb", "# frozen_string_literal: true\n\nOj.mimic_JSON\nOj.optimize_rails\n")
        .write("lib/payload.rb", r##"class Payload
  def self.generated(value)
    Oj.generate(value)
  end

  def self.generated_or(value)
    Oj.generate(value)
  rescue JSON::GeneratorError
    :not_finite
  end

  def self.decode(text)
    Oj.load(text)
  end

  def self.decode_symbols(text)
    Oj.load(text, symbol_keys: true)
  end

  def self.guarded(text)
    Oj.load(text)
  rescue Oj::ParseError
    :oj_rescued
  rescue JSON::ParserError
    :json_rescued
  end

  def self.guarded_symbols(text)
    Oj.load(text, symbol_keys: true)
  rescue JSON::ParserError
    :bad
  end
end
"##)
        .run_spinel(r##"raise "generate" unless Payload.generated({a: :b, h: "<&>", n: [1.5, nil, true]}) == %({"a":"b","h":"<&>","n":[1.5,null,true]})
raise "generate infinity" unless Payload.generated_or({x: Float::INFINITY}) == :not_finite
raise "generate nan" unless Payload.generated_or({x: Float::NAN}) == :not_finite
raise "load" unless Payload.decode(%({"a":[1,2.5,null,true],"b":{"c":"d"}})) == {"a" => [1, 2.5, nil, true], "b" => {"c" => "d"}}
raise "load nil" unless Payload.decode(nil).nil?
raise "load integer" unless Payload.decode(5) == 5
raise "load symbols" unless Payload.decode_symbols(%({"a":{"b":1}})) == {a: {b: 1}}
raise "parse error" unless Payload.guarded("{x") == :json_rescued
raise "load array" unless Payload.decode([1]) == [1]
raise "load array nil" unless Payload.guarded([nil]) == :json_rescued
raise "load array symbol" unless Payload.guarded([:a]) == :json_rescued
raise "load array hash" unless Payload.guarded([{"a" => 1}]) == :json_rescued
raise "load array symbols" unless Payload.decode_symbols(%([{"a":1}])) == [{a: 1}]
raise "load bad array symbols" unless Payload.guarded_symbols([{"a" => 1}]) == :bad
raise "load rational" unless Payload.guarded(Rational(1, 2)) == :json_rescued
raise "load infinity" unless Payload.decode(Float::INFINITY).infinite?
raise "load nan" unless Payload.decode(Float::NAN).nan?
raise "load hash" unless Payload.guarded({"a" => 1}) == :json_rescued
raise "load symbol" unless Payload.guarded(:x) == :json_rescued
puts "oj passed"
"##);
    run.assert_passes();
    assert!(run.stdout.contains("oj passed"));
}

/// The native half of `emit_and_run::named_capture_matches_assign_their_locals`.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn named_capture_matches_assign_their_locals_natively() {
    let run = emit_and_run::real_blog()
        .write("lib/matcher.rb", r##"class Matcher
  def self.map_name(html)
    /usemap=\s*['"]#(?<map_name>\S+?)['"]/m =~ html
    map_name
  end

  def self.pair(text)
    if /(?<a>\d+)-(?<b>\d+)/ =~ text
      [a, b]
    else
      [a, b, :none]
    end
  end

  def self.index(text)
    /(?<w>x)/ =~ text
  end
end
"##)
        .run_spinel_slim(&[], r##"raise "map" unless Matcher.map_name(%(<img usemap="#m1">)) == "m1"
raise "map none" unless Matcher.map_name("none").nil?
raise "pair" unless Matcher.pair("1-2") == ["1", "2"]
raise "pair none" unless Matcher.pair("x") == [nil, nil, :none]
raise "index" unless Matcher.index("abx") == 2
raise "index none" unless Matcher.index("q").nil?
puts "named captures passed"
"##);
    run.assert_passes();
    assert!(run.stdout.contains("named captures passed"));
}

#[path = "spinel_toolchain/db_binary_literal.rs"]
mod db_binary_literal;
#[path = "spinel_toolchain/solid_queue_clear.rs"]
mod solid_queue_clear;

#[path = "support/full_forwarding.rs"]
mod full_forwarding;

#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn full_forwarding_keeps_the_native_argument_contract() {
    let run = emit_and_run::real_blog()
        .write("app/services/packet_relay.rb", full_forwarding::SOURCE)
        .run_spinel_slim(&[], full_forwarding::ASSERTIONS);
    run.assert_passes();
    assert_eq!(run.stdout, "full forwarding contract passed\n");
}

#[path = "spinel_toolchain/data_declaration_composition.rs"]
mod data_declaration_composition;

#[path = "support/erb_util_json_escape.rs"]
mod erb_util_json_escape;
#[path = "spinel_toolchain/erb_util_json_escape.rs"]
mod erb_util_json_escape_native;
#[path = "support/application_message_verifier.rs"]
mod application_message_verifier;
#[path = "spinel_toolchain/application_message_verifier.rs"]
mod application_message_verifier_native;
#[path = "support/temporal_attribute_values_app.rs"]
mod temporal_attribute_values_app;
#[path = "spinel_toolchain/temporal_attribute_values.rs"]
mod temporal_attribute_values;
#[path = "support/dirty_will_change.rs"]
mod dirty_will_change_contract;
#[path = "spinel_toolchain/dirty_will_change.rs"]
mod dirty_will_change;
#[path = "support/array_as_json_elements_app.rs"]
mod array_as_json_elements_app;
#[path = "spinel_toolchain/array_as_json_elements.rs"]
mod array_as_json_elements;
#[path = "support/dirty_changed_attributes.rs"]
mod dirty_changed_attributes_contract;
#[path = "spinel_toolchain/dirty_changed_attributes.rs"]
mod dirty_changed_attributes;
#[path = "support/keyword_splat_beside_keywords.rs"]
mod keyword_splat_beside_keywords_contract;
#[path = "spinel_toolchain/keyword_splat_beside_keywords.rs"]
mod keyword_splat_beside_keywords;
#[path = "support/dirty_changes_applied.rs"]
mod dirty_changes_applied_contract;
#[path = "spinel_toolchain/dirty_generic_receivers.rs"]
mod dirty_generic_receivers;
#[path = "support/dirty_generic_receivers_app.rs"]
mod dirty_generic_receivers_app;
#[path = "spinel_toolchain/dirty_changes_applied.rs"]
mod dirty_changes_applied;
#[path = "support/forwarding_spinel_native.rs"]
mod forwarding_spinel_native;
#[path = "spinel_toolchain/forwarding_spinel_native.rs"]
mod forwarding_spinel_native_tests;
#[path = "support/dirty_reload.rs"]
mod dirty_reload_contract;
#[path = "spinel_toolchain/dirty_reload.rs"]
mod dirty_reload;
#[path = "spinel_toolchain/view_url_request_host.rs"]
mod view_url_request_host;
#[path = "support/form_field_empty_value_app.rs"]
mod form_field_empty_value_app;
#[path = "support/record_clone_app.rs"]
mod record_clone_app;
#[path = "spinel_toolchain/record_dup.rs"]
mod record_dup;
#[path = "support/record_dup_app.rs"]
mod record_dup_app;
#[path = "spinel_toolchain/record_clone.rs"]
mod record_clone;
#[path = "support/qualified_loop_app.rs"]
mod qualified_loop_app;
#[path = "spinel_toolchain/qualified_loop_constant.rs"]
mod qualified_loop_constant;
#[path = "spinel_toolchain/typeid_port.rs"]
mod typeid_port;
#[path = "spinel_toolchain/form_field_empty_value.rs"]
mod form_field_empty_value;
#[path = "spinel_toolchain/form_option_presence.rs"]
mod form_option_presence;
#[path = "support/form_field_reader_app.rs"]
mod form_field_reader_app;
#[path = "spinel_toolchain/form_field_reader.rs"]
mod form_field_reader;
#[path = "support/template_iteration_app.rs"]
mod template_iteration_app;
#[path = "spinel_toolchain/template_iteration.rs"]
mod template_iteration;
#[path = "support/new_record_nil_id_app.rs"]
mod new_record_nil_id_app;
#[path = "spinel_toolchain/new_record_nil_id.rs"]
mod new_record_nil_id;
#[path = "support/setter_assignment_value_app.rs"]
mod setter_assignment_value_app;
#[path = "spinel_toolchain/setter_assignment_value.rs"]
mod setter_assignment_value;
#[path = "support/required_ignored_lib_file.rs"]
mod required_ignored_lib_file_contract;
#[path = "spinel_toolchain/required_ignored_lib_file.rs"]
mod required_ignored_lib_file;
#[path = "support/relation_block_select.rs"]
mod relation_block_select_contract;
#[path = "spinel_toolchain/relation_block_select.rs"]
mod relation_block_select;
#[path = "support/const_class_eval_defs.rs"]
mod const_class_eval_defs_contract;
#[path = "spinel_toolchain/const_class_eval_defs.rs"]
mod const_class_eval_defs;
#[path = "support/route_param_suffix_app.rs"]
mod route_param_suffix_app;
#[path = "spinel_toolchain/route_param_suffix.rs"]
mod route_param_suffix;
#[path = "support/button_to_get_app.rs"]
mod button_to_get_app;
#[path = "spinel_toolchain/button_to_get.rs"]
mod button_to_get;
#[path = "support/ivar_yield_helper_app.rs"]
mod ivar_yield_helper_app;
#[path = "spinel_toolchain/ivar_yield_helper.rs"]
mod ivar_yield_helper;
#[path = "support/bare_render_app.rs"]
mod bare_render_app;
#[path = "support/param_rows_pluck_app.rs"]
mod param_rows_pluck_app;
#[path = "spinel_toolchain/param_rows_pluck.rs"]
mod param_rows_pluck;
#[path = "support/find_a_list_app.rs"]
mod find_a_list_app;
#[path = "spinel_toolchain/find_a_list.rs"]
mod find_a_list;
#[path = "spinel_toolchain/bare_render.rs"]
mod bare_render;
#[path = "support/inherited_action_app.rs"]
mod inherited_action_app;
#[path = "spinel_toolchain/inherited_action.rs"]
mod inherited_action;
#[path = "support/partial_prefixes_app.rs"]
mod partial_prefixes_app;
#[path = "spinel_toolchain/partial_prefixes.rs"]
mod partial_prefixes;
#[path = "support/active_hash_app.rs"]
mod active_hash_app;
#[path = "spinel_toolchain/active_hash.rs"]
mod active_hash;
#[path = "support/activerecord_import_app.rs"]
mod activerecord_import_app;
#[path = "spinel_toolchain/activerecord_import.rs"]
mod activerecord_import;
#[path = "support/count_column_app.rs"]
mod count_column_app;
#[path = "support/attribute_api_names_app.rs"]
mod attribute_api_names_app;
#[path = "support/has_many_before_after_add_app.rs"]
mod has_many_before_after_add_app;
#[path = "spinel_toolchain/has_many_before_after_add.rs"]
mod has_many_before_after_add;
#[path = "support/has_many_new_attrs_app.rs"]
mod has_many_new_attrs_app;
#[path = "spinel_toolchain/has_many_push_answer.rs"]
mod has_many_push_answer;
#[path = "support/has_many_push_answer_app.rs"]
mod has_many_push_answer_app;
#[path = "spinel_toolchain/has_many_new_attrs.rs"]
mod has_many_new_attrs;
#[path = "support/errors_message_app.rs"]
mod errors_message_app;
#[path = "spinel_toolchain/errors_message.rs"]
mod errors_message;
#[path = "support/paperclip_app.rs"]
mod paperclip_app;
#[path = "spinel_toolchain/paperclip.rs"]
mod paperclip;
#[path = "support/aws_s3_app.rs"]
mod aws_s3_app;
#[path = "spinel_toolchain/aws_s3.rs"]
mod aws_s3;
#[path = "support/paperclip_s3_app.rs"]
mod paperclip_s3_app;
#[path = "spinel_toolchain/paperclip_s3.rs"]
mod paperclip_s3;
#[path = "support/paperclip_store_app.rs"]
mod paperclip_store_app;
#[path = "spinel_toolchain/paperclip_store.rs"]
mod paperclip_store;
#[path = "spinel_toolchain/count_column.rs"]
mod count_column;
#[path = "support/composite_key_app.rs"]
mod composite_key_app;
#[path = "spinel_toolchain/composite_key.rs"]
mod composite_key;
#[path = "support/optimistic_locking_app.rs"]
mod optimistic_locking_app;
#[path = "spinel_toolchain/optimistic_locking.rs"]
mod optimistic_locking;
#[path = "spinel_toolchain/attribute_api_attribute_names.rs"]
mod attribute_api_attribute_names;
#[path = "support/delegate_block_app.rs"]
mod delegate_block_app;
#[path = "spinel_toolchain/delegate_block.rs"]
mod delegate_block;
#[path = "support/delegate_over_ignored_column_app.rs"]
mod delegate_over_ignored_column_app;
#[path = "spinel_toolchain/delegate_over_ignored_column.rs"]
mod delegate_over_ignored_column;
#[path = "support/as_json_only_list_app.rs"]
mod as_json_only_list_app;
#[path = "spinel_toolchain/as_json_only_list.rs"]
mod as_json_only_list;
#[path = "support/params_symbol_keys_app.rs"]
mod params_symbol_keys_app;
#[path = "spinel_toolchain/params_symbol_keys.rs"]
mod params_symbol_keys;
#[path = "support/forbid_raw_params_app.rs"]
mod forbid_raw_params_app;
#[path = "spinel_toolchain/forbid_raw_params.rs"]
mod forbid_raw_params;
#[path = "support/rescue_from_env_guard_app.rs"]
mod rescue_from_env_guard_app;
#[path = "spinel_toolchain/rescue_from_env_guard.rs"]
mod rescue_from_env_guard;
#[path = "support/url_options_hash_local_app.rs"]
mod url_options_hash_local_app;
#[path = "spinel_toolchain/url_options_hash_local.rs"]
mod url_options_hash_local;
#[path = "support/validates_associated_app.rs"]
mod validates_associated_app;
#[path = "spinel_toolchain/validates_associated.rs"]
mod validates_associated;
#[path = "support/formless_collection_select_app.rs"]
mod formless_collection_select_app;
#[path = "spinel_toolchain/formless_collection_select.rs"]
mod formless_collection_select;
#[path = "support/as_json_keyword_call_app.rs"]
mod as_json_keyword_call_app;
#[path = "support/params_merge_wins_app.rs"]
mod params_merge_wins_app;
#[path = "spinel_toolchain/params_merge_wins.rs"]
mod params_merge_wins;
#[path = "support/send_data_type_app.rs"]
mod send_data_type_app;
#[path = "spinel_toolchain/send_data_type.rs"]
mod send_data_type;
#[path = "support/response_status_app.rs"]
mod response_status_app;
#[path = "spinel_toolchain/response_status.rs"]
mod response_status;
#[path = "support/view_begin_rescue_app.rs"]
mod view_begin_rescue_app;
#[path = "spinel_toolchain/view_begin_rescue.rs"]
mod view_begin_rescue;
#[path = "support/paginate_helper_app.rs"]
mod paginate_helper_app;
#[path = "spinel_toolchain/paginate_helper.rs"]
mod paginate_helper;
#[path = "support/page_links_app.rs"]
mod page_links_app;
#[path = "spinel_toolchain/page_links.rs"]
mod page_links;
#[path = "support/date_select_app.rs"]
mod date_select_app;
#[path = "spinel_toolchain/date_select.rs"]
mod date_select;
#[path = "support/date_input_app.rs"]
mod date_input_app;
#[path = "spinel_toolchain/date_input.rs"]
mod date_input;
#[path = "support/render_json_options_app.rs"]
mod render_json_options_app;
#[path = "spinel_toolchain/render_json_options.rs"]
mod render_json_options;
#[path = "support/json_nullable_strings_app.rs"]
mod json_nullable_strings_app;
#[path = "spinel_toolchain/json_nullable_strings.rs"]
mod json_nullable_strings;
#[path = "support/json_render_writer_escape_app.rs"]
mod json_render_writer_escape_app;
#[path = "spinel_toolchain/as_json_keyword_call.rs"]
mod as_json_keyword_call;
#[path = "spinel_toolchain/json_render_writer_escape.rs"]
mod json_render_writer_escape;
#[path = "support/filter_ivar_type_app.rs"]
mod filter_ivar_type_app;
#[path = "spinel_toolchain/filter_ivar_type.rs"]
mod filter_ivar_type;
#[path = "support/jbuilder_cases.rs"]
#[allow(dead_code)]
mod jbuilder_cases;
#[path = "support/jbuilder_trees_app.rs"]
mod jbuilder_trees_app;
#[path = "spinel_toolchain/jbuilder_trees.rs"]
mod jbuilder_trees;
#[path = "support/jbuilder_names_app.rs"]
mod jbuilder_names_app;
#[path = "spinel_toolchain/jbuilder_names.rs"]
mod jbuilder_names;
#[path = "support/job_keyword_defaults_app.rs"]
mod job_keyword_defaults_app;
#[path = "spinel_toolchain/job_keyword_defaults.rs"]
mod job_keyword_defaults;
#[path = "spinel_toolchain/jbuilder_blocks_and_values.rs"]
mod jbuilder_blocks_and_values;
#[path = "support/time_tag_text_app.rs"]
mod time_tag_text_app;
#[path = "support/truncate_html_safe_app.rs"]
mod truncate_html_safe_app;
#[path = "support/render_to_string_html_app.rs"]
mod render_to_string_html_app;
#[path = "support/own_field_error_proc_app.rs"]
mod own_field_error_proc_app;
#[path = "support/lone_plural_form_app.rs"]
mod lone_plural_form_app;
#[path = "support/app_plurals_app.rs"]
mod app_plurals_app;
#[path = "spinel_toolchain/render_to_string_html.rs"]
mod render_to_string_html;
#[path = "spinel_toolchain/own_field_error_proc.rs"]
mod own_field_error_proc;
#[path = "spinel_toolchain/lone_plural_form.rs"]
mod lone_plural_form;
#[path = "spinel_toolchain/app_plurals.rs"]
mod app_plurals;
#[path = "support/has_one_autosave_validates_app.rs"]
mod has_one_autosave_validates_app;
#[path = "spinel_toolchain/has_one_autosave_validates.rs"]
mod has_one_autosave_validates;
#[path = "spinel_toolchain/view_text_values.rs"]
mod view_text_values;
#[path = "support/params_named_multiparameter_app.rs"]
mod params_named_multiparameter_app;
#[path = "spinel_toolchain/params_named_multiparameter.rs"]
mod params_named_multiparameter;
#[path = "support/typed_store_dates_app.rs"]
mod typed_store_dates_app;
#[path = "spinel_toolchain/typed_store_dates.rs"]
mod typed_store_dates;
#[path = "support/tableless_named_for_table_app.rs"]
mod tableless_named_for_table_app;
#[path = "spinel_toolchain/tableless_named_for_table.rs"]
mod tableless_named_for_table;
#[path = "support/temporal_bounds_app.rs"]
mod temporal_bounds_app;
#[path = "spinel_toolchain/temporal_bounds.rs"]
mod temporal_bounds;
#[path = "support/base_helpers_app.rs"]
mod base_helpers_app;
#[path = "spinel_toolchain/base_helpers.rs"]
mod base_helpers;
#[path = "support/before_commit_app.rs"]
mod before_commit_app;
#[path = "spinel_toolchain/before_commit.rs"]
mod before_commit;
#[path = "support/literal_hash_labels_app.rs"]
mod literal_hash_labels_app;
#[path = "spinel_toolchain/literal_hash_labels.rs"]
mod literal_hash_labels;
#[path = "support/repeated_model_macro_app.rs"]
mod repeated_model_macro_app;
#[path = "spinel_toolchain/repeated_model_macro.rs"]
mod repeated_model_macro;
#[path = "support/splat_constants_app.rs"]
mod splat_constants_app;
#[path = "spinel_toolchain/splat_constants.rs"]
mod splat_constants;
#[path = "support/singleton_mixins_app.rs"]
mod singleton_mixins_app;
#[path = "spinel_toolchain/singleton_mixins.rs"]
mod singleton_mixins;

#[path = "support/tag_argument_order_app.rs"]
mod tag_argument_order_app;
#[path = "spinel_toolchain/tag_argument_order.rs"]
mod tag_argument_order;

#[path = "support/helper_method_scope_app.rs"]
mod helper_method_scope_app;
#[path = "spinel_toolchain/helper_method_scope.rs"]
mod helper_method_scope;

#[path = "support/alias_after_private_app.rs"]
mod alias_after_private_app;
#[path = "spinel_toolchain/alias_after_private.rs"]
mod alias_after_private;

#[path = "support/prepended_own_def_app.rs"]
mod prepended_own_def_app;
#[path = "spinel_toolchain/prepended_own_def.rs"]
mod prepended_own_def;
#[path = "support/numericality_read_bounds_app.rs"]
mod numericality_read_bounds_app;
#[path = "spinel_toolchain/numericality_read_bounds.rs"]
mod numericality_read_bounds;
#[path = "support/inherited_column_reader_app.rs"]
mod inherited_column_reader_app;
#[path = "spinel_toolchain/inherited_column_reader.rs"]
mod inherited_column_reader;
#[path = "support/attribute_api_super_app.rs"]
mod attribute_api_super_app;
#[path = "spinel_toolchain/attribute_api_super.rs"]
mod attribute_api_super;
#[path = "support/enum_input_type_app.rs"]
mod enum_input_type_app;
#[path = "spinel_toolchain/enum_input_type.rs"]
mod enum_input_type;
#[path = "support/model_same_file_reopen_app.rs"]
mod model_same_file_reopen_app;
#[path = "spinel_toolchain/model_same_file_reopen.rs"]
mod model_same_file_reopen;
#[path = "support/singleton_object_app.rs"]
mod singleton_object_app;
#[path = "spinel_toolchain/singleton_object.rs"]
mod singleton_object;
#[path = "support/loop_hook_alias_app.rs"]
mod loop_hook_alias_app;
#[path = "spinel_toolchain/loop_hook_alias.rs"]
mod loop_hook_alias;
#[path = "support/loop_alias_reader_splat_app.rs"]
mod loop_alias_reader_splat_app;
#[path = "spinel_toolchain/loop_alias_reader_splat.rs"]
mod loop_alias_reader_splat;
#[path = "support/model_name_collision_app.rs"]
mod model_name_collision_app;
#[path = "spinel_toolchain/model_name_collision.rs"]
mod model_name_collision;
#[path = "support/frozen_directive_app.rs"]
mod frozen_directive_app;
#[path = "spinel_toolchain/frozen_directive.rs"]
mod frozen_directive;
#[path = "support/unassigned_not_null_app.rs"]
mod unassigned_not_null_app;
#[path = "spinel_toolchain/unassigned_not_null.rs"]
mod unassigned_not_null;
#[path = "support/callback_or_assign_app.rs"]
mod callback_or_assign_app;
#[path = "spinel_toolchain/callback_or_assign.rs"]
mod callback_or_assign;
#[path = "support/attribute_column_type_app.rs"]
mod attribute_column_type_app;
#[path = "spinel_toolchain/attribute_column_type.rs"]
mod attribute_column_type;
#[path = "support/temporal_column_default_app.rs"]
mod temporal_column_default_app;
#[path = "spinel_toolchain/temporal_column_default.rs"]
mod temporal_column_default;
#[path = "support/haml_forms_app.rs"]
mod haml_forms_app;
#[path = "spinel_toolchain/haml_forms.rs"]
mod haml_forms;
#[path = "support/haml_attributes_app.rs"]
mod haml_attributes_app;
#[path = "spinel_toolchain/haml_attributes.rs"]
mod haml_attributes;
#[path = "support/autoload_setup_app.rs"]
mod autoload_setup_app;
#[path = "spinel_toolchain/autoload_setup.rs"]
mod autoload_setup;
#[path = "support/insert_all_values_app.rs"]
mod insert_all_values_app;
#[path = "spinel_toolchain/insert_all_values.rs"]
mod insert_all_values;
#[path = "support/association_scope_times_app.rs"]
mod association_scope_times_app;
#[path = "spinel_toolchain/association_scope_times.rs"]
mod association_scope_times;
#[path = "support/safe_navigation_on_false_app.rs"]
mod safe_navigation_on_false_app;
#[path = "spinel_toolchain/safe_navigation_on_false.rs"]
mod safe_navigation_on_false;
#[path = "support/relation_past_array_app.rs"]
mod relation_past_array_app;
#[path = "spinel_toolchain/relation_past_array.rs"]
mod relation_past_array;
#[path = "support/attachments_partial_app.rs"]
mod attachments_partial_app;
#[path = "spinel_toolchain/attachments_partial.rs"]
mod attachments_partial;
#[path = "support/attr_readonly_app.rs"]
mod attr_readonly_app;
#[path = "spinel_toolchain/attr_readonly.rs"]
mod attr_readonly;
#[path = "support/none_and_where_scope_app.rs"]
mod none_and_where_scope_app;
#[path = "spinel_toolchain/none_and_where_scope.rs"]
mod none_and_where_scope;
#[path = "support/human_attribute_name_locale_app.rs"]
mod human_attribute_name_locale_app;
#[path = "spinel_toolchain/human_attribute_name_locale.rs"]
mod human_attribute_name_locale;
#[path = "support/direct_route_order_app.rs"]
mod direct_route_order_app;
#[path = "spinel_toolchain/direct_route_order.rs"]
mod direct_route_order;
#[path = "support/hook_def_over_own_app.rs"]
mod hook_def_over_own_app;
#[path = "spinel_toolchain/hook_def_over_own.rs"]
mod hook_def_over_own;
#[path = "support/own_association_query_app.rs"]
mod own_association_query_app;
#[path = "spinel_toolchain/own_association_query.rs"]
mod own_association_query;
#[path = "support/undecided_owner_query_app.rs"]
mod undecided_owner_query_app;
#[path = "spinel_toolchain/undecided_owner_query.rs"]
mod undecided_owner_query;
#[path = "support/untyped_return_app.rs"]
mod untyped_return_app;
#[path = "spinel_toolchain/untyped_return.rs"]
mod untyped_return;
#[path = "support/untyped_test_helper_app.rs"]
mod untyped_test_helper_app;
#[path = "spinel_toolchain/untyped_test_helper.rs"]
mod untyped_test_helper;
#[path = "support/action_rendered_partial_app.rs"]
mod action_rendered_partial_app;
#[path = "spinel_toolchain/action_rendered_partial.rs"]
mod action_rendered_partial;
#[path = "support/attachment_find_by_id_app.rs"]
mod attachment_find_by_id_app;
#[path = "spinel_toolchain/attachment_find_by_id.rs"]
mod attachment_find_by_id;
#[path = "support/listed_sends_app.rs"]
mod listed_sends_app;
#[path = "spinel_toolchain/listed_sends.rs"]
mod listed_sends;
#[path = "support/picked_columns_app.rs"]
mod picked_columns_app;
#[path = "spinel_toolchain/picked_columns.rs"]
mod picked_columns;
#[path = "support/redirect_locations_app.rs"]
mod redirect_locations_app;
#[path = "spinel_toolchain/redirect_locations.rs"]
mod redirect_locations;
#[path = "support/response_values_app.rs"]
mod response_values_app;
#[path = "spinel_toolchain/response_values.rs"]
mod response_values;
#[path = "support/insert_all_partial_index_app.rs"]
mod insert_all_partial_index_app;
#[path = "spinel_toolchain/insert_all_partial_index.rs"]
mod insert_all_partial_index;
#[path = "support/unverified_request_app.rs"]
mod unverified_request_app;
#[path = "spinel_toolchain/unverified_request.rs"]
mod unverified_request;
#[path = "support/concurrent_mutable_struct_app.rs"]
mod concurrent_mutable_struct_app;
#[path = "spinel_toolchain/concurrent_mutable_struct.rs"]
mod concurrent_mutable_struct;
#[path = "support/framework_named_actions_app.rs"]
mod framework_named_actions_app;
#[path = "spinel_toolchain/framework_named_actions.rs"]
mod framework_named_actions;
#[path = "support/request_readers_app.rs"]
mod request_readers_app;
#[path = "spinel_toolchain/request_readers.rs"]
mod request_readers;
#[path = "support/gem_binding_app.rs"]
mod gem_binding_app;
#[path = "spinel_toolchain/gem_binding.rs"]
mod gem_binding;
#[path = "support/cookie_options_app.rs"]
mod cookie_options_app;
#[path = "spinel_toolchain/cookie_options.rs"]
mod cookie_options;

#[path = "support/unsafe_redirect_error_app.rs"]
mod unsafe_redirect_error_app;
#[path = "spinel_toolchain/unsafe_redirect_error.rs"]
mod unsafe_redirect_error;
#[path = "support/request_format_app.rs"]
mod request_format_app;
#[path = "spinel_toolchain/request_format.rs"]
mod request_format;
#[path = "support/flash_types_app.rs"]
mod flash_types_app;
#[path = "spinel_toolchain/flash_types.rs"]
mod flash_types;
#[path = "support/url_for_hash_app.rs"]
mod url_for_hash_app;
#[path = "spinel_toolchain/url_for_hash.rs"]
mod url_for_hash;
#[path = "support/super_that_renders_app.rs"]
mod super_that_renders_app;
#[path = "spinel_toolchain/super_that_renders.rs"]
mod super_that_renders;
#[path = "support/permitted_lists_app.rs"]
mod permitted_lists_app;
#[path = "spinel_toolchain/permitted_lists.rs"]
mod permitted_lists;
#[path = "support/permit_constants_app.rs"]
mod permit_constants_app;
#[path = "spinel_toolchain/permit_constants.rs"]
mod permit_constants;
#[path = "support/request_variant_app.rs"]
mod request_variant_app;
#[path = "spinel_toolchain/request_variant.rs"]
mod request_variant;
#[path = "support/variant_templates_app.rs"]
mod variant_templates_app;
#[path = "spinel_toolchain/variant_templates.rs"]
mod variant_templates;
#[path = "support/plain_attr_app.rs"]
mod plain_attr_app;
#[path = "spinel_toolchain/plain_attr.rs"]
mod plain_attr;
#[path = "support/delegated_alias_app.rs"]
mod delegated_alias_app;
#[path = "spinel_toolchain/delegated_alias.rs"]
mod delegated_alias;
#[path = "support/reopened_mixins_app.rs"]
mod reopened_mixins_app;
#[path = "spinel_toolchain/reopened_mixins.rs"]
mod reopened_mixins;
#[path = "support/controller_response_forms_app.rs"]
mod controller_response_forms_app;
#[path = "spinel_toolchain/controller_response_forms.rs"]
mod controller_response_forms;
#[path = "support/request_mixin_gem_app.rs"]
mod request_mixin_gem_app;
#[path = "spinel_toolchain/request_mixin_gem.rs"]
mod request_mixin_gem;
#[path = "support/token_for_include_app.rs"]
mod token_for_include_app;
#[path = "spinel_toolchain/token_for_include.rs"]
mod token_for_include;

#[path = "spinel_toolchain/view_compact_blank.rs"]
mod view_compact_blank;
#[path = "spinel_toolchain/rubyzip_forms.rs"]
mod rubyzip_forms;
#[path = "support/useragent_version_port_app.rs"]
mod useragent_version_port_app;
#[path = "spinel_toolchain/useragent_version_port.rs"]
mod useragent_version_port;
#[path = "support/forwarded_anonymous_rest_app.rs"]
mod forwarded_anonymous_rest_app;
#[path = "spinel_toolchain/forwarded_anonymous_rest.rs"]
mod forwarded_anonymous_rest;
#[path = "support/data_factory_qualified_regex_app.rs"]
mod data_factory_qualified_regex_app;
#[path = "spinel_toolchain/data_factory_qualified_regex.rs"]
mod data_factory_qualified_regex;
#[path = "support/controller_data_factory.rs"]
mod controller_data_factory_contract;
#[path = "spinel_toolchain/controller_data_factory.rs"]
mod controller_data_factory;
