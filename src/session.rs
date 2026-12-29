//! Bootstrap facade for the analyze → post-analyze-lower sequence that
//! every emit path runs after ingest.
//!
//! The full ingest → analyze → lower → diagnose dance is spread across
//! seven entry points (the three transpile/build drivers here, plus
//! `emit_preview`, `roundhouse-check`, the MCP server, and the LSP), and
//! a `roundhouse analyze` CLI is planned that must not become copy #8.
//! But those seven do NOT share one sequence: the *ingest* wrapping is
//! genuinely per-entry-point (plain `ingest_app`, a Prism-diagnostic
//! scope, a VFS overlay for the editor, survey mode on/off) and so is
//! the diagnostic post-processing (`diagnose`, ingest-gap attribution,
//! residue merging). Four of them — `emit_preview`, `roundhouse-check`,
//! MCP, LSP — deliberately run analyze *without* the post-analyze
//! lowerings, because they consume source-shaped IR (previews, type
//! checks, hovers), so pulling them through a lowering facade would
//! change their behavior, not dedup it.
//! Concern-accessor admission during ingest does inspect an isolated
//! analyzed/lowered copy for generated ownership. It does not lower the
//! returned App; source consumers still analyze its original shape.
//!
//! What the three emit-bound drivers (`roundhouse` transpile,
//! `dump_ir`, `project::build_site`) genuinely share is the step right
//! after ingest: build the analyzer, run it, then apply the shared
//! post-analyze lowerings against its class registry to reach the
//! emit-ready IR. That single seam lives here so the planned CLI has one
//! obvious function to call and the three drivers can't reconstruct it
//! subtly differently. Ingest and diagnostic handling stay at the call
//! sites, where their variation actually is.

use crate::app::App;
use crate::diagnostic::Diagnostic;

/// Analyze `app` in place and apply the shared post-analyze lowerings,
/// leaving it in the emit-ready IR shape the transpile driver, the site
/// build, and the IR dump all consume. Returns the post-analyze residue
/// diagnostics (sites a pass had to leave dynamic, with the reason);
/// callers that have no diagnostic surface — `project::build_site` —
/// discard them.
///
/// This is analyze **plus** [`crate::lower::apply_post_analyze_lowerings`];
/// entry points that want source-shaped IR (LSP/MCP/preview/check) call
/// `Analyzer` directly and skip the lowerings on purpose.
pub fn analyze_and_lower(app: &mut App) -> Vec<Diagnostic> {
    analyze_and_lower_with_target(app, crate::build_target::BuildTarget::Ruby)
}

fn analyze_and_lower_with_target(app: &mut App, target: crate::build_target::BuildTarget) -> Vec<Diagnostic> {
    // The translate fold reads the plans typing made over the same catalog.
    crate::lower::i18n_translate::with_session_plans(|| analyze_and_lower_in_session(app, target))
}

fn analyze_and_lower_in_session(app: &mut App, target: crate::build_target::BuildTarget) -> Vec<Diagnostic> {
    if target == crate::build_target::BuildTarget::Spinel {
        crate::ingest::source_gem_autoload::answer_nil(app);
    } else {
        // Only Spinel needs the type to read a key. On the Ruby family the options are a real Hash, and the type would
        // turn an ActiveSupport method (`symbolize_keys`) into a key read.
        app.config_for_options = false;
    }
    // Unflatten test helpers that must keep Ruby keyword parameters (e.g.
    // context-bound defaults like `headers: @headers` or `**splat` callers)
    // before analysis so their inferred signatures and `normalize_trailing_kwargs`
    // see the real keyword contract instead of a positional Hash parameter.
    crate::lower::helper_kwargs::unflatten_test_helpers(app);
    let mut analyzer = crate::analyze::Analyzer::new(app);
    analyzer.analyze(app);
    // Before the shake: a render that becomes `render_in` is what reaches the object's rendering code (a gem's).
    let renderable_changed = crate::lower::renderable::apply(app);
    // Typed again without the gem code the program does not reach: its calls are no evidence for what the reached code is
    // passed, as Warden's `update(label, &block)`, which nothing calls, would type `add`'s strategy `untyped`.
    // When the shake trims the app, it runs a fresh full analysis immediately, so skip the redundant intermediate pass.
    if crate::source_gem_shake::shakes_source_gems(app, target)
        && let Some(trimmed) = crate::source_gem_shake::shake(app)
    {
        *app = trimmed;
        analyzer = crate::analyze::Analyzer::new(app);
        analyzer.analyze(app);
    } else if renderable_changed {
        analyzer = crate::analyze::Analyzer::new(app);
        analyzer.analyze(app);
    }
    #[cfg(feature = "memory-census")]
    crate::memory_census::census("after analyze", app);
    app.helper_diagnostics = Some(crate::analyze::diagnose_helper_modules(app));
    // Only the registry outlives the analysis (and the session's translate plans, until the fold has read them).
    #[cfg(feature = "memory-census")]
    let registry = if crate::memory_census::enabled() { analyzer.census_drop() } else { analyzer.into_class_registry() };
    #[cfg(not(feature = "memory-census"))]
    let registry = analyzer.into_class_registry();
    let diagnostics = crate::timings::phase("post-analyze lowerings", || {
        crate::lower::apply_post_analyze_lowerings_for(app, &registry, target)
    });
    #[cfg(feature = "memory-census")]
    if crate::memory_census::enabled() {
        crate::memory_census::census("after lowerings", app);
    }
    diagnostics
}

/// Not a type's zero: a save that never assigned the column is refused by the DDL's NOT NULL, as in Rails.
fn hold_unassigned_columns_nil(app: &mut App) {
    for table in app.schema.tables.values_mut() {
        for column in table.columns.iter_mut().filter(|c| c.starts_nil_though_not_null()) {
            column.nil_until_saved = true;
            column.nullable = true;
        }
    }
    for model in &mut app.models {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
        for column in table.columns.iter().filter(|c| c.nil_until_saved && !c.primary_key) {
            if let Some(ty) = model.attributes.fields.get_mut(&column.name) {
                *ty = crate::ingest::model::ty_of_column_slot(column);
            }
        }
    }
}

/// [`analyze_and_lower`] for the app one target emits: the target's own
/// pre-analysis choices first. A target that stores PostgreSQL array
/// columns as the Array Rails reads types them so
/// (`lower::array_columns`); every other target sees the ingested app.
pub fn analyze_and_lower_for(app: &mut App, target: crate::build_target::BuildTarget) -> Vec<Diagnostic> {
    for column in app.schema.tables.values_mut().flat_map(|table| &mut table.columns) {
        column.legacy_default_persistence = !target.supports_generated_column_insert_returning();
    }
    // A setter macro's call is replayed by the targets that write a class body as code, its String frozen
    // where its file froze it; any other keeps main's unmodelled call (`ingest::app_extension_calls`).
    let replays = matches!(target, crate::build_target::BuildTarget::Ruby | crate::build_target::BuildTarget::Jruby | crate::build_target::BuildTarget::Spinel);
    let setter_calls: crate::det::HashMap<crate::span::Span, bool> = std::mem::take(&mut app.setter_macro_calls).into_iter().collect();
    if !setter_calls.is_empty() {
        crate::lower::for_each_hook_body(app, &mut |expr| {
            let Some(&frozen) = setter_calls.get(&expr.span) else { return };
            let crate::expr::ExprNode::Send { args, .. } = &mut *expr.node else { return };
            if !replays {
                expr.decisions &= !crate::expr::REPLAYED_CLASS_BODY;
            } else if frozen && let [arg] = args.as_mut_slice() {
                let literal = arg.clone();
                let freeze = crate::expr::ExprNode::Send { recv: Some(literal.clone()), method: crate::ident::Symbol::from("freeze"), args: Vec::new(), block: None, parenthesized: false };
                *arg = crate::expr::Expr::new(literal.span, freeze);
            }
        });
    }
    // Not in analyze_and_lower_in_session: strict-target emitters and their tests come through `analyze_and_lower` too.
    let ruby_family = replays;
    crate::lower::clock_columns::mark(app, ruby_family);
    for column in app.schema.tables.values_mut().flat_map(|table| &mut table.columns) {
        column.nil_until_saved = ruby_family && column.primary_key;
        column.enum_input_kept = false;
    }
    if ruby_family {
        crate::lower::attribute_column_types::apply(app);
        for model in &app.models {
            let Some(table) = app.schema.tables.get_mut(&model.table.0) else { continue };
            for column in table.columns.iter_mut().filter(|c| model.enums.contains_key(&c.name)) {
                column.enum_input_kept = true;
                // Not a nullable one: the mark also means the DDL refuses NULL.
                column.nil_until_saved |= !column.nullable;
            }
        }
        hold_unassigned_columns_nil(app);
    }
    if ruby_family {
        app.native_library_keywords = true;
        app.partial_rows = true;
        app.native_data_super_keywords = matches!(target, crate::build_target::BuildTarget::Ruby | crate::build_target::BuildTarget::Jruby);
        app.native_object_extend = matches!(target, crate::build_target::BuildTarget::Ruby | crate::build_target::BuildTarget::Jruby);
        app.pins_unresolved_params = true;
        for class in &mut app.library_classes {
            for method in class.methods_mut() {
                for param in &mut method.params {
                    if param.from_keyword {
                        param.keyword = true;
                        param.from_keyword = false;
                    }
                    if param.from_kwrest {
                        param.keyword = true;
                        param.rest = true;
                        param.default = None;
                        param.from_kwrest = false;
                    }
                }
            }
        }
        for tm in &mut app.test_modules {
            for class in &mut tm.inner_classes {
                for method in class.methods_mut() {
                    for param in &mut method.params {
                        if param.from_keyword {
                            param.keyword = true;
                            param.from_keyword = false;
                        }
                        if param.from_kwrest {
                            param.keyword = true;
                            param.rest = true;
                            param.default = None;
                            param.from_kwrest = false;
                        }
                    }
                }
            }
        }
    }
    if !ruby_family {
        crate::ingest::inherited_accessors::copy_down(app);
        crate::lower::for_each_emit_body(app, &mut leave_rows_whole);
    }
    crate::ingest::inherited_accessors::copy_to_param_down(app);
    // CRuby keeps `Ractor.make_shareable` and `&Ractor.shareable_proc` as written; no other target has `Ractor` (JRuby never shipped it, Spinel's is unchecked).
    if target != crate::build_target::BuildTarget::Ruby {
        crate::lower::ractor_shareable::lower(app);
    }
    if !matches!(target, crate::build_target::BuildTarget::Ruby | crate::build_target::BuildTarget::Jruby) {
        crate::ingest::class_new_factory::install_aot_base_attrs(app);
    }
    if target.stores_array_columns() {
        crate::lower::array_columns::store_arrays(app);
    }
    if ruby_family {
        crate::ingest::concern_order::write_out(app);
        crate::ingest::habtm::expand(app);
        crate::ingest::own_serializable_hash::expand(app);
    }
    if target.lowers_nested_attributes() {
        crate::ingest::nested_attributes::expand(app);
        crate::ingest::nested_attributes::expand_autosave(app);
    }
    let mut refused = if target.lowers_validates_with() {
        let mut found = crate::ingest::validates_with::expand(app);
        found.extend(crate::ingest::validate_block::expand(app));
        crate::ingest::mailer_defaults::expand(app);
        crate::ingest::has_many_hold::expand(app);
        found.extend(crate::ingest::has_many_hold::dropped_callbacks(app, true));
        crate::ingest::collection_writes::expand(app);
        crate::ingest::has_one_write::expand(app);
        found.extend(crate::ingest::has_one_write::refuse(app, true));
        found.extend(crate::ingest::each_validator::expand(app, target.as_str()));
        found.extend(crate::ingest::mailer_helpers::apply(app, target.as_str()));
        found.extend(crate::ingest::mailer_callbacks::expand(app, target.as_str()));
        crate::ingest::mail_delivery_classes::expand(app);
        crate::ingest::mail_hooks::expand(app);
        found
    } else {
        let mut found = crate::ingest::each_validator::refuse(app, target.as_str());
        found.extend(crate::ingest::has_many_hold::dropped_callbacks(app, false));
        found.extend(crate::ingest::sitemap_config::refuse(app, target.as_str()));
        found.extend(crate::lower::serialize::refuse_coded(app, target.as_str()));
        found.extend(crate::ingest::mailer_callbacks::refuse(app, target.as_str()));
        found.extend(crate::ingest::mail_hooks::refuse(app, target.as_str()));
        found.extend(crate::ingest::has_one_write::refuse(app, false));
        found.extend(crate::ingest::own_serializable_hash::refuse(app, target.as_str()));
        found.extend(crate::ingest::validate_block::refuse(app, target.as_str()));
        if !matches!(target, crate::build_target::BuildTarget::Blog | crate::build_target::BuildTarget::Futamura) {
            found.extend(crate::lower::encrypts::refuse_non_ruby(app, target.as_str()));
        }
        found
    };
    if !target.parses_numericality_input() {
        refused.extend(crate::ingest::app::refuse_read_numericality_bounds(app, target.as_str()));
        refused.extend(crate::ingest::app::refuse_numericality_allow_on_untyped(app, target.as_str()));
    }
    if !target.has_runtime_relation() {
        refused.extend(crate::lower::untyped_subclass_diagnostics(app));
        refused.extend(crate::lower::model_to_library::schema::temporal_attribute_default_diagnostics(app, target.as_str()));
        refused.extend(crate::lower::model_to_library::schema::enum_label_spells_value_diagnostics(app, target.as_str()));
    }
    let strict = !ruby_family && !matches!(target, crate::build_target::BuildTarget::Blog | crate::build_target::BuildTarget::Futamura);
    if strict {
        refused.extend(crate::lower::ruby_family_url_helpers::refuse(app, target.as_str()));
        // Not beside `copy_down`: the passes since then may still give a module a method.
        refused.extend(crate::ingest::module_methods::copy_into_models(app, target.as_str()));
    }
    refused.extend(analyze_and_lower_with_target(app, target));
    if strict {
        crate::ingest::module_methods::drop_included(app);
        refused.extend(crate::lower::route_slugs::refuse_nilable(app, target));
    }
    refused
}

/// The targets that write no Ruby hand a block's lone parameter the whole row, whatever stood behind it.
fn leave_rows_whole(expr: &mut crate::expr::Expr) {
    if expr.hint() == &Some(crate::expr::IrHint::TakesRowApart) {
        expr.set_hint(None);
    }
    expr.node.for_each_child_mut(&mut leave_rows_whole);
}

/// What the target's own tree answers, which `check` still reports for the targets that do not: an external include
/// or constant the lockfile places, and what [`drop_runtime_answered`] drops.
pub fn drop_answered_by_target(app: &App, target: crate::build_target::BuildTarget, diags: &mut Vec<Diagnostic>) {
    use crate::build_target::BuildTarget;
    drop_runtime_answered(target, diags);
    // CRuby can carry an external include only when the lockfile uniquely
    // identifies its gem and the defining source has a matching literal
    // top-level require. Keep check's source diagnostic and all strict-target
    // refusals unchanged.
    if matches!(target, BuildTarget::Ruby | BuildTarget::Jruby) {
        let (external_namespaces, supported_includes) = if target == BuildTarget::Ruby {
            (crate::gems::locked_external_gem_namespaces(app), crate::gems::statically_resolved_external_includes(app))
        } else {
            (crate::gems::native_extension_gem_namespaces(app), Default::default())
        };
        let mut external_roots = crate::gems::ExternalRootIndex::new(&external_namespaces);
        diags.retain(|diagnostic| match &diagnostic.kind {
            crate::diagnostic::DiagnosticKind::Unsupported {
                construct, detail, ..
            } if construct.as_str() == "include" => !supported_includes.contains_key(detail),
            crate::diagnostic::DiagnosticKind::Unsupported {
                construct, detail, ..
            } if construct.as_str() == "constant" => !external_roots.names_any(detail),
            _ => true,
        });
    }
}

/// What the Ruby family's runtime answers, which every other target refuses: a custom form builder's own methods
/// (its overlay carries Rails' FormBuilder) and a gem file's statements (`ingest::gem_load_program` runs them in the
/// file's program).
pub fn drop_runtime_answered(target: crate::build_target::BuildTarget, diags: &mut Vec<Diagnostic>) {
    use crate::build_target::BuildTarget;
    // Spinel's and CRuby's SQLite Db open the pools of an app that routes by role and shard (`ingest::database_ownership`);
    // other targets keep the refusal.
    if matches!(target, BuildTarget::Spinel | BuildTarget::Ruby) {
        diags.retain(|diagnostic| !matches!(&diagnostic.kind, crate::diagnostic::DiagnosticKind::Unsupported { construct, .. } if construct.as_str() == "database_routes"));
    }
    if matches!(target, BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel) {
        diags.retain(|diagnostic| !matches!(&diagnostic.kind, crate::diagnostic::DiagnosticKind::Unsupported { target: Some(only), .. } if only.as_str() == "strict targets"));
    }
    if !matches!(target, BuildTarget::Ruby | BuildTarget::Jruby) {
        return;
    }
    diags.retain(|diagnostic| match &diagnostic.kind {
        crate::diagnostic::DiagnosticKind::Unsupported { construct, .. } if construct.as_str() == "custom form builder method" => false,
        crate::diagnostic::DiagnosticKind::Unsupported { target: Some(only), construct, .. } => {
            !(only.as_str() == "spinel" && construct.as_str() == "gem file statement")
        }
        _ => true,
    });
}
