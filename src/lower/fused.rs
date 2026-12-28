//! One post-order walk for independent post-analyze send rewrites.
//!
//! Each of these passes used to call [`super::for_each_hook_body`] (and
//! usually walk views too) on its own. The rewrites do not consume each
//! other's output — they match disjoint method names — so applying them
//! at every node in one walk is equivalent to N sequential walks and
//! drops the quadratic tree traffic on large apps.
//!
//! Surfaces stay the same as the original per-pass walks: every rewrite
//! runs on hook bodies; view/test coverage matches the pass it came from.
//! Most fused rewrites match disjoint method names. The mid-group
//! `route_format_suffix` wrap (`call + ".ext"`) is the exception:
//! position/host follow-ups still run on that inner helper.
//!
//! Six walks, split by ordering constraints: the early group runs
//! before any pass that mutates argument lists; the context group sits
//! after mocha (`try_guard` last, so minted method names are not fed
//! back into this walk); the pre-tag group sits after the STI
//! predecessor cluster and before `tag_builder`; the narrow and mid
//! groups sit after `tag_builder` and before `kwsplat`; the late group
//! runs after `kwsplat` (and after `tag_builder`, which `capture_inline`
//! depends on).

use crate::app::App;
use crate::expr::{Expr, ExprNode, InterpPart, Literal};
use crate::ident::Symbol;
use std::collections::BTreeSet;
use crate::det::HashSet;

pub fn apply_fused_independent_rewrites(app: &mut App, target: crate::build_target::BuildTarget) {
    let skip_exclude = super::exclude_predicate::app_defines_exclude(app);
    let skip_in = super::in_predicate::app_defines_in(app);
    let skip_to_date = super::inquiry::app_string_methods(app).contains(&crate::ident::Symbol::from("to_date"));
    let skip_including = super::including::app_defines_including(app);
    let skip_string_access = app.native_object_extend;
    let sentence_defaults = super::enumerable_ext::sentence_defaults_from_i18n(&app.i18n);
    let token_generators = super::secure_token::Generators::of(app);
    let fold = super::errors_full_messages::Fold::of(app, target == crate::build_target::BuildTarget::Ruby);
    let block_select = super::relation_select_block::BlockSelect::of(app, target);
    let bang_save_after_validation = matches!(
        target,
        crate::build_target::BuildTarget::Ruby
            | crate::build_target::BuildTarget::Jruby
            | crate::build_target::BuildTarget::Spinel
    );

    let controllers: HashSet<crate::ident::ClassId> = app.controllers.iter().map(|c| c.name.clone()).collect();
    let own_redirect_back = app.controllers.iter().any(|c| c.actions().any(|a| a.name.as_str() == "redirect_back"));
    let types_stand = matches!(
        target,
        crate::build_target::BuildTarget::Spinel | crate::build_target::BuildTarget::Ruby | crate::build_target::BuildTarget::Jruby
    ) && super::render_content_type::app_sets_content_type(app);
    super::for_each_owned_hook_body(app, &mut |owner, body| {
        let site = (owner, &fold);
        let tokens = (owner, &token_generators);
        let types_stand = types_stand && owner.is_some_and(|o| controllers.contains(o));
        let in_controller = !own_redirect_back && owner.is_some_and(|o| controllers.contains(o));
        walk_postorder(body, &mut |e| {
            rewrite_hook_node(e, block_select, skip_exclude, skip_in, skip_to_date, skip_including, skip_string_access, &sentence_defaults, bang_save_after_validation, &tokens, &site);
            if in_controller {
                super::redirect_back::rewrite_node(e);
            }
            if types_stand {
                super::render_content_type::rewrite_node(e);
            }
        });
    });
    // Not a hook body: `has_many :recent, -> { where(created_at: ..Time.zone.now) }` runs on the target's relation (#1744).
    super::for_each_association_scope(app, &mut |_, scope| walk_postorder(scope, &mut |e| rewrite_time_node(e, skip_to_date)));
    for view in &mut app.views {
        let site = (None, &fold);
        let tokens = (None, &token_generators);
        walk_postorder(&mut view.body, &mut |e| {
            rewrite_view_node(e, block_select, skip_exclude, skip_in, skip_to_date, skip_including, skip_string_access, &sentence_defaults, &tokens, &site);
        });
    }
    super::for_each_test_body(app, &mut |body| {
        let site = (None, &fold);
        walk_postorder(body, &mut |e| rewrite_test_node(e, skip_string_access, &sentence_defaults, bang_save_after_validation, &site));
    });
    // Every emit-bound root of a test module is a generator call site —
    // a helper's parameter default (`def token(value =
    // Article.generate_unique_secure_token(length: 32))`), a constant —
    // and `for_each_test_body` reaches only the bodies. The other test
    // rewrites keep the surface of the walks they came from.
    let tokens = (None, &token_generators);
    for tm in &mut app.test_modules {
        super::for_each_test_module_body(tm, &mut |body| {
            walk_postorder(body, &mut |e| super::secure_token::rewrite_node(e, &tokens));
        });
    }
    super::presence_in::rewrite_test_roots(app);
}

/// Independent rewrites that must observe ingested (or already
/// `kwsplat`-expanded) argument lists, and `capture_inline` which
/// must see `tag_builder`'s synthesized `capture` blocks.
pub fn apply_fused_late_rewrites(app: &mut App, target: crate::build_target::BuildTarget) {
    let skip_cache = super::rails_cache::app_binds_cache_store(app);
    let escapes = app.native_object_extend;
    // The ruby family's runtime reads the file itself, and names it: a call site's `File.binread` has lost the name.
    let reads_files = target.has_runtime_relation();
    super::for_each_hook_body(app, &mut |body| {
        walk_postorder(body, &mut |e| rewrite_late_hook_node(e, skip_cache, escapes, reads_files));
    });
    for view in &mut app.views {
        walk_postorder(&mut view.body, &mut super::attachables_grep::rewrite_node);
    }
    super::for_each_test_body(app, &mut |body| {
        walk_postorder(body, &mut super::attachables_grep::rewrite_node);
    });
}

/// Context-heavy independent send rewrites that still do a full tree
/// walk each: collect per-pass tables once, then one hook walk, one
/// test walk, and one view walk matching the original surfaces.
/// `try_guard` is last: it mints arbitrary method names from a literal
/// symbol, so a later fused rewrite that keyed on those names would see
/// new children the sequential order never walked. `attribute_aliases`
/// still runs after this walk for that reason.
pub fn apply_fused_context_rewrites(app: &mut App, zoned_time: bool, dynamic_respond_to: bool) {
    let taken = super::time_current::TakenFormats::take(app);
    let formats = taken.formats();
    let mut gid_models: BTreeSet<Symbol> = BTreeSet::new();
    let mut gid_signed: BTreeSet<Symbol> = BTreeSet::new();
    let materialized = super::assoc_pluck::materialized_assoc_names(app);
    let try_definers = super::try_guard::collect_definers(app);
    let try_parents = super::try_guard::collect_parents(app);

    super::for_each_hook_body(app, &mut |body| {
        walk_postorder(body, &mut |e| {
            super::time_current::rewrite_node(e, &formats, zoned_time);
            super::global_id_locate::rewrite_node(e, &mut gid_models, &mut gid_signed);
            super::assoc_pluck::rewrite_node(e, &materialized);
            super::relation_update::rewrite_node(e);
            super::try_guard::rewrite_node(e, &try_definers, &try_parents, dynamic_respond_to);
        });
    });
    super::for_each_association_scope(app, &mut |_, scope| {
        walk_postorder(scope, &mut |e| super::time_current::rewrite_node(e, &formats, zoned_time));
    });
    super::for_each_test_body(app, &mut |body| {
        walk_postorder(body, &mut |e| {
            super::time_current::rewrite_node(e, &formats, zoned_time);
            super::webmock::rewrite_node(e);
            // Same Array wall as hook bodies: campfire's destroy test
            // plucks `room.memberships` for the enqueued job's args.
            super::assoc_pluck::rewrite_node(e, &materialized);
            super::relation_update::rewrite_node(e);
            super::try_guard::rewrite_node(e, &try_definers, &try_parents, dynamic_respond_to);
        });
    });
    // Fixture ERB too: `closes_at: <%= 1.day.from_now.to_fs(:db) %>` is
    // the fixture idiom for a time column, and the emitted loader
    // evaluates it like any test body, where `to_fs` would raise.
    for fixture in &mut app.fixtures {
        // Fixture ERB is never analyzed, so a preamble local bound to a
        // Date (`<% due = Date.new(2026, 1, 2) %>`) is typed here, where
        // `to_fs` reads the type, by the same spelling a direct receiver
        // is known by. In evaluation order: each read takes the binding
        // it sees, a write of anything but a Date undoes it, and the
        // record values, evaluated after the preamble, take what is left.
        let mut date_locals: BTreeSet<Symbol> = BTreeSet::new();
        for e in fixture.preamble.iter_mut() {
            type_date_locals(e, &mut date_locals);
        }
        if !date_locals.is_empty() {
            let values = fixture.records.values_mut().flat_map(|record| record.values_mut()).filter_map(|value| match value {
                crate::dialect::FixtureValue::Ruby(e) => Some(e),
                crate::dialect::FixtureValue::Scalar(_) => None,
            });
            for e in values {
                type_date_locals(e, &mut date_locals.clone());
            }
        }
        let records = fixture.records.values_mut().flat_map(|record| record.values_mut());
        let values = records.filter_map(|value| match value {
            crate::dialect::FixtureValue::Ruby(e) => Some(e),
            crate::dialect::FixtureValue::Scalar(_) => None,
        });
        for e in fixture.preamble.iter_mut().chain(values) {
            walk_postorder(e, &mut |e| super::time_current::rewrite_node(e, &formats, zoned_time));
        }
    }
    // `try_guard` also rewrites test constants and inner-class methods,
    // which `for_each_test_body` does not reach, and `webmock` the
    // inner-class methods: an included test helper is carried in as
    // inner classes (campfire's `PushServiceTestHelper#with_push_service`
    // switches WebMock off around its real TLS server).
    for tm in &mut app.test_modules {
        for (_, value) in &mut tm.constants {
            walk_postorder(value, &mut |e| {
                super::try_guard::rewrite_node(e, &try_definers, &try_parents, dynamic_respond_to);
                // Crystal no longer rewrites this spelling at print time,
                // and `for_each_test_body` does not reach constants.
                super::time_calendar::ground_crystal_time_bridge(e);
            });
        }
        for ic in &mut tm.inner_classes {
            for m in ic.methods_mut() {
                walk_postorder(&mut m.body, &mut |e| {
                    super::webmock::rewrite_node(e);
                    super::try_guard::rewrite_node(e, &try_definers, &try_parents, dynamic_respond_to);
                    super::time_calendar::ground_crystal_time_bridge(e);
                });
            }
        }
    }
    for view in &mut app.views {
        walk_postorder(&mut view.body, &mut |e| {
            super::global_id_locate::rewrite_node(e, &mut gid_models, &mut gid_signed);
            super::try_guard::rewrite_node(e, &try_definers, &try_parents, dynamic_respond_to);
        });
    }

    taken.restore(app);
    app.global_id_locate_models.extend(gid_models);
    app.global_id_locate_signed_models.extend(gid_signed);
}

/// Independent rewrites after the STI predecessor cluster and before
/// `tag_builder`. Surfaces match the original per-pass walks:
/// `attribute_aliases` starts with an in-model walk then hooks/tests/views;
/// `sti_is_a` is hooks+views; job/cookie tests are tests only;
/// `controller_class_render` is hooks plus per-test attachment locals;
/// `sum_symbol` is model methods/unknown last so its new `to_a`/`sum`
/// children are not fed to the other fused rewrites.
pub fn apply_fused_pre_tag_rewrites(app: &mut App, target: crate::build_target::BuildTarget) {
    super::framework_named_actions::rename_calls(app);
    super::framework_named_actions::name_request_variant(app);
    if matches!(target, crate::build_target::BuildTarget::Spinel) {
        super::framework_named_actions::name_request_method(app);
    }
    super::attribute_aliases::receiver::prove(app);
    let models = super::attribute_aliases::Models::of(app, target);
    let sti_names = super::sti_is_a::subclass_type_names(app);
    let contracts = super::controller_class_render::call_contracts(app);
    let none = HashSet::default();
    let ruby_family = matches!(
        target,
        crate::build_target::BuildTarget::Ruby
            | crate::build_target::BuildTarget::Spinel
            | crate::build_target::BuildTarget::Jruby
    );

    for model in &mut app.models {
        for item in &mut model.body {
            use crate::dialect::{Association, ModelBodyItem};
            match item {
                ModelBodyItem::Method { method, .. } => {
                    walk_postorder(&mut method.body, &mut |e| {
                        super::attribute_aliases::rewrite_node(e, &models, true);
                    });
                }
                ModelBodyItem::Scope { scope, .. } => {
                    walk_postorder(&mut scope.body, &mut |e| {
                        super::attribute_aliases::rewrite_node(e, &models, true);
                    });
                }
                ModelBodyItem::Callback { callback, .. } => {
                    if let Some(cond) = &mut callback.condition {
                        walk_postorder(cond, &mut |e| {
                            super::attribute_aliases::rewrite_node(e, &models, true);
                        });
                    }
                }
                ModelBodyItem::Validation { validation, .. } => {
                    if let Some(cond) = &mut validation.if_cond {
                        walk_postorder(cond, &mut |e| {
                            super::attribute_aliases::rewrite_node(e, &models, true);
                        });
                    }
                    if let Some(cond) = &mut validation.unless_cond {
                        walk_postorder(cond, &mut |e| {
                            super::attribute_aliases::rewrite_node(e, &models, true);
                        });
                    }
                }
                ModelBodyItem::Unknown { expr, .. } => {
                    walk_postorder(expr, &mut |e| {
                        super::attribute_aliases::rewrite_node(e, &models, true);
                    });
                }
                ModelBodyItem::Association {
                    assoc: Association::HasMany { extension, .. },
                    ..
                } => {
                    for m in extension.iter_mut() {
                        walk_postorder(&mut m.body, &mut |e| {
                            super::attribute_aliases::rewrite_node(e, &models, true);
                        });
                    }
                }
                _ => {}
            }
        }
    }

    super::for_each_hook_body(app, &mut |body| {
        walk_postorder(body, &mut |e| {
            super::attribute_aliases::rewrite_node(e, &models, false);
            super::sti_is_a::rewrite_node(e, &sti_names);
            super::controller_class_render::rewrite_node(e, &contracts, &none);
            if ruby_family {
                super::uploaded_copy_stream::rewrite_node(e);
            }
        });
    });
    for view in &mut app.views {
        walk_postorder(&mut view.body, &mut |e| {
            super::attribute_aliases::rewrite_node(e, &models, false);
            super::sti_is_a::rewrite_node(e, &sti_names);
            if ruby_family {
                super::uploaded_copy_stream::rewrite_node(e);
            }
        });
    }
    for tm in &mut app.test_modules {
        let builders = super::controller_class_render::attachment_builders(&tm.helpers);
        if let Some(setup) = &mut tm.setup {
            let locals = super::controller_class_render::attachment_locals(setup, &builders);
            walk_postorder(setup, &mut |e| {
                super::attribute_aliases::rewrite_node(e, &models, false);
                super::job_test_only::rewrite_node(e);
                super::test_cookie_jar::rewrite_node(e);
                super::controller_class_render::rewrite_node(e, &contracts, &locals);
                if ruby_family {
                    super::uploaded_copy_stream::rewrite_node(e);
                }
            });
        }
        for t in &mut tm.tests {
            let locals = super::controller_class_render::attachment_locals(&t.body, &builders);
            walk_postorder(&mut t.body, &mut |e| {
                super::attribute_aliases::rewrite_node(e, &models, false);
                super::job_test_only::rewrite_node(e);
                super::test_cookie_jar::rewrite_node(e);
                super::controller_class_render::rewrite_node(e, &contracts, &locals);
                if ruby_family {
                    super::uploaded_copy_stream::rewrite_node(e);
                }
            });
        }
        for h in &mut tm.helpers {
            let locals = super::controller_class_render::attachment_locals(&h.body, &builders);
            walk_postorder(&mut h.body, &mut |e| {
                super::attribute_aliases::rewrite_node(e, &models, false);
                super::job_test_only::rewrite_node(e);
                super::test_cookie_jar::rewrite_node(e);
                super::controller_class_render::rewrite_node(e, &contracts, &locals);
                if ruby_family {
                    super::uploaded_copy_stream::rewrite_node(e);
                }
            });
        }
    }

    let sums = super::sum_symbol::SumContext::of(app, ruby_family);
    super::for_each_sided_hook_body(app, &mut |owner, side, body| {
        // `self` is a record in a model's instance method.
        let record = owner.filter(|_| side == Some(crate::dialect::MethodReceiver::Instance));
        walk_postorder(body, &mut |e| super::sum_symbol::rewrite_node(e, &sums, record));
    });
}

/// Controller/library/model-only independent rewrites. Surfaces match
/// the original per-pass walks: `request_index` is controllers only;
/// `session_options`/`status_literal` add library methods;
/// `to_param_residue` adds model methods. Not folded into the mid hook
/// walk, which would rewrite `request[]` in helpers and views.
pub fn apply_fused_narrow_rewrites(app: &mut App) {
    use crate::dialect::{ControllerBodyItem, ModelBodyItem};
    for controller in &mut app.controllers {
        for item in &mut controller.body {
            match item {
                ControllerBodyItem::Action { action, .. } => {
                    for (_name, default) in &mut action.opt_params {
                        walk_postorder(default, &mut |e| {
                            super::request_index::rewrite_node(e);
                            super::session_options::rewrite_node(e);
                        });
                    }
                    walk_postorder(&mut action.body, &mut rewrite_narrow_controller_node);
                }
                ControllerBodyItem::Unknown { expr, .. } => {
                    walk_postorder(expr, &mut rewrite_narrow_controller_node);
                }
                _ => {}
            }
        }
    }
    for class in &mut app.library_classes {
        for m in class.methods_mut() {
            walk_postorder(&mut m.body, &mut |e| {
                super::session_options::rewrite_node(e);
                super::status_literal::rewrite_node(e);
                super::to_param_residue::rewrite_node(e);
            });
        }
    }
    for model in &mut app.models {
        for item in &mut model.body {
            if let ModelBodyItem::Method { method, .. } = item {
                walk_postorder(&mut method.body, &mut super::to_param_residue::rewrite_node);
            }
        }
    }
}

fn rewrite_narrow_controller_node(e: &mut Expr) {
    super::request_index::rewrite_node(e);
    super::session_options::rewrite_node(e);
    super::status_literal::rewrite_node(e);
    super::to_param_residue::rewrite_node(e);
}

/// Independent rewrites after `tag_builder` and before `kwsplat`: route
/// helpers, enum symbols, `has_json` flatten, and assoc `loaded?`/
/// `.target`. Collect tables once; one owned-hook walk, one view walk,
/// one test walk. Tests skip `position_path_params`, matching the
/// original `route_url_options` surface.
pub fn apply_fused_mid_rewrites(app: &mut App, target: crate::build_target::BuildTarget) {
    let helpers = super::route_format_suffix::route_helper_names(app);
    let path_params = if helpers.is_empty() {
        Default::default()
    } else {
        super::route_url_options::bare_url_helper_receivers(app, &helpers);
        super::route_url_options::helper_path_params(app)
    };
    let enum_map = super::enum_symbols::enum_columns(app, target.has_runtime_relation());
    let json_map = super::has_json::has_json_columns(&app.models);
    let by_model = super::assoc_loaded::has_many_by_model(app);
    let readers = super::assoc_loaded::association_readers_by_model(app);
    let flat_loaded = super::assoc_loaded::flat_loaded_by_model(app);
    let sole_includer = app.sole_includer_of_modules();
    let own_url_options = super::route_url_options::classes_with_own_url_options(app);

    super::for_each_owned_hook_body(app, &mut |owner, body| {
        walk_postorder(body, &mut |e| {
            rewrite_mid_node(
                e,
                owner,
                &helpers,
                &path_params,
                true,
                &enum_map,
                &json_map,
                &sole_includer,
                &by_model,
                &readers,
                &flat_loaded,
                &own_url_options,
            );
        });
    });
    for view in &mut app.views {
        walk_postorder(&mut view.body, &mut |e| {
            rewrite_mid_node(
                e,
                None,
                &helpers,
                &path_params,
                true,
                &enum_map,
                &json_map,
                &sole_includer,
                &by_model,
                &readers,
                &flat_loaded,
                &own_url_options,
            );
        });
    }
    super::for_each_test_body(app, &mut |body| {
        walk_postorder(body, &mut |e| {
            rewrite_mid_node(
                e,
                None,
                &helpers,
                &path_params,
                false,
                &enum_map,
                &json_map,
                &sole_includer,
                &by_model,
                &readers,
                &flat_loaded,
                &own_url_options,
            );
        });
    });
}

fn rewrite_mid_node(
    e: &mut Expr,
    enclosing: Option<&crate::ident::ClassId>,
    helpers: &crate::det::HashSet<String>,
    path_params: &crate::det::HashMap<String, Vec<String>>,
    position_path: bool,
    enum_map: &super::enum_symbols::EnumMap,
    json_map: &super::has_json::HasJsonColumns,
    sole_includer: &crate::det::HashMap<crate::ident::ClassId, crate::ident::ClassId>,
    by_model: &crate::det::HashMap<crate::ident::ClassId, crate::det::HashSet<Symbol>>,
    readers: &crate::det::HashMap<crate::ident::ClassId, crate::det::HashSet<Symbol>>,
    flat_loaded: &crate::det::HashMap<crate::ident::ClassId, crate::det::HashSet<Symbol>>,
    own_url_options: &crate::det::HashSet<crate::ident::ClassId>,
) {
    if !helpers.is_empty() {
        let own = enclosing.is_some_and(|c| own_url_options.contains(c));
        super::route_format_suffix::rewrite_node(e, helpers);
        // Format suffix can wrap a helper as `<call> + ".ext"`. Sequential
        // walks still visit that inner `recv: None` send; a fused callback
        // would otherwise only see `+` and skip position/host rewrites.
        if is_format_suffix_wrap(e, helpers) {
            if let ExprNode::Send { recv: Some(inner), .. } = &mut *e.node {
                apply_route_url_followups(inner, position_path, path_params, helpers, own);
            }
        } else {
            apply_route_url_followups(e, position_path, path_params, helpers, own);
        }
    }
    if !enum_map.is_empty() {
        super::enum_symbols::rewrite_node(e, enum_map, enclosing);
    }
    if !json_map.is_empty() {
        super::has_json::rewrite_node(e, json_map);
    }
    super::assoc_loaded::rewrite_node(e, enclosing, sole_includer, by_model, readers, flat_loaded);
    super::arel_sql_order::rewrite_node(e);
}

fn apply_route_url_followups(
    target: &mut Expr,
    position_path: bool,
    path_params: &crate::det::HashMap<String, Vec<String>>,
    helpers: &crate::det::HashSet<String>,
    own_url_options: bool,
) {
    if position_path {
        super::route_url_options::rewrite_position_node(target, path_params);
    }
    super::route_url_options::rewrite_owned_node(target, helpers, own_url_options);
}

/// True when `route_format_suffix` just replaced a helper with concat.
fn is_format_suffix_wrap(e: &Expr, helpers: &HashSet<String>) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node else {
        return false;
    };
    if method.as_str() != "+" || args.len() != 1 {
        return false;
    }
    let looks_like_ext = match &*args[0].node {
        ExprNode::Lit { value: Literal::Str { value } } => value.starts_with('.'),
        ExprNode::StringInterp { parts } => {
            matches!(parts.first(), Some(InterpPart::Text { value }) if value == ".")
        }
        _ => false,
    };
    looks_like_ext
        && matches!(
            &*r.node,
            ExprNode::Send { recv: None, method: m, .. } if helpers.contains(m.as_str())
        )
}

fn rewrite_hook_node(
    e: &mut Expr,
    block_select: super::relation_select_block::BlockSelect,
    skip_exclude: bool,
    skip_in: bool,
    skip_to_date: bool,
    skip_including: bool,
    skip_string_access: bool,
    sentence_defaults: &[String; 3],
    bang_save_after_validation: bool,
    tokens: &super::secure_token::Site<'_>,
    full_messages: &super::errors_full_messages::Site<'_>,
) {
    super::pathname_ctor::rewrite_node(e);
    super::array_ordinal::rewrite_node(e);
    super::save_without_validation::rewrite_node_for(e, bang_save_after_validation);
    super::random_formatter::rewrite_node(e);
    super::number_to_fs::rewrite_node(e);
    super::string_core_ext::rewrite_fused_node(e);
    super::to_json::rewrite_node(e);
    super::preloader::rewrite_node(e);
    super::bigdecimal::rewrite_node(e);
    super::range_enumerable::rewrite_node(e);
    super::csv_generate::rewrite_node(e);
    super::presence_in::rewrite_node(e);
    super::secure_token::rewrite_node(e, tokens);
    super::enumerable_ext::rewrite_node_with_sentence(e, skip_string_access, sentence_defaults);
    super::boolean_cast::rewrite_node(e);
    super::values_at_splat::rewrite_node(e);
    if !skip_exclude {
        super::exclude_predicate::rewrite_node(e);
    }
    if !skip_in {
        super::in_predicate::rewrite_node(e);
    }
    if !skip_including {
        super::including::rewrite_node(e);
    }
    super::exists_conditions::rewrite_node(e);
    super::destroy_by::rewrite_node(e);
    super::literal_append::rewrite_node(e);
    super::byte_size::rewrite_node(e);
    super::ruby2_keywords_hash::rewrite_node(e);
    super::dirty_predicate_kwargs::rewrite_node(e);
    super::relation_select_block::rewrite_node(e, block_select);
    super::arel_attribute::rewrite_node(e);
    super::attr_or_assign::rewrite_node(e);
    super::group_count::rewrite_node(e);
    super::errors_full_messages::rewrite_node(e, full_messages);
    super::each_with_index::rewrite_node(e);
    // Last: produces `ActiveSupport.*` / Range nodes no earlier fused
    // rewrite keys on. `where_range_split` still runs sequentially
    // afterwards and walks those Ranges.
    rewrite_time_node(e, skip_to_date);
}

fn rewrite_time_node(e: &mut Expr, skip_to_date: bool) {
    if !skip_to_date {
        super::time_calendar::rewrite_string_to_date(e);
    }
    super::time_calendar::rewrite_node(e);
}

fn rewrite_view_node(
    e: &mut Expr,
    block_select: super::relation_select_block::BlockSelect,
    skip_exclude: bool,
    skip_in: bool,
    skip_to_date: bool,
    skip_including: bool,
    skip_string_access: bool,
    sentence_defaults: &[String; 3],
    tokens: &super::secure_token::Site<'_>,
    full_messages: &super::errors_full_messages::Site<'_>,
) {
    super::pathname_ctor::rewrite_node(e);
    super::array_ordinal::rewrite_node(e);
    super::random_formatter::rewrite_node(e);
    super::number_to_fs::rewrite_node(e);
    super::string_core_ext::rewrite_fused_node(e);
    super::to_json::rewrite_node(e);
    super::preloader::rewrite_node(e);
    super::bigdecimal::rewrite_node(e);
    super::range_enumerable::rewrite_node(e);
    super::csv_generate::rewrite_node(e);
    super::presence_in::rewrite_node(e);
    super::secure_token::rewrite_node(e, tokens);
    super::enumerable_ext::rewrite_node_with_sentence(e, skip_string_access, sentence_defaults);
    super::boolean_cast::rewrite_node(e);
    if !skip_exclude {
        super::exclude_predicate::rewrite_node(e);
    }
    if !skip_in {
        super::in_predicate::rewrite_node(e);
    }
    if !skip_including {
        super::including::rewrite_node(e);
    }
    super::exists_conditions::rewrite_node(e);
    super::destroy_by::rewrite_node(e);
    super::literal_append::rewrite_node(e);
    super::dirty_predicate_kwargs::rewrite_node(e);
    super::relation_select_block::rewrite_node(e, block_select);
    super::arel_attribute::rewrite_node(e);
    super::relation_update::rewrite_node(e);
    super::errors_full_messages::rewrite_node(e, full_messages);
    super::each_with_index::rewrite_node(e);
    rewrite_time_node(e, skip_to_date);
}

fn rewrite_test_node(e: &mut Expr, skip_string_access: bool, sentence_defaults: &[String; 3], bang_save_after_validation: bool, full_messages: &super::errors_full_messages::Site<'_>) {
    super::save_without_validation::rewrite_node_for(e, bang_save_after_validation);
    super::preloader::rewrite_node(e);
    super::bigdecimal::rewrite_node(e);
    super::range_enumerable::rewrite_node(e);
    super::enumerable_ext::rewrite_node_with_sentence(e, skip_string_access, sentence_defaults);
    super::byte_size::rewrite_node(e);
    super::ruby2_keywords_hash::rewrite_node(e);
    super::dirty_predicate_kwargs::rewrite_node(e);
    super::errors_full_messages::rewrite_node(e, full_messages);
    super::time_calendar::rewrite_find_zone(e);
}

fn rewrite_late_hook_node(e: &mut Expr, skip_cache: bool, escapes: bool, reads_files: bool) {
    if !skip_cache {
        super::rails_cache::rewrite_node(e);
    }
    super::capture_inline::rewrite_node(e, escapes);
    super::and_return::rewrite_node(e);
    super::case_lambda::rewrite_node(e);
    super::system_exception::rewrite_node(e);
    super::perform_all_later::rewrite_node(e);
    super::attachables_grep::rewrite_node(e);
    if !reads_files {
        super::send_file::rewrite_node(e);
    }
}

/// One step of the fixture-local Date flow (`apply_fused_context_rewrites`):
/// `dates` holds the locals bound to a Date at this point. A read is
/// typed from it; an assignment evaluates its value first (whose own
/// writes count), then binds or unbinds its target. Anything that is not
/// straight-line (a branch, a loop, a block) is walked in order from
/// what holds on entry, and afterwards forgets every local it writes,
/// since which write ran isn't known after it.
fn type_date_locals(e: &mut Expr, dates: &mut BTreeSet<Symbol>) {
    use crate::expr::LValue;
    match &mut *e.node {
        ExprNode::Seq { exprs } => {
            for e in exprs {
                type_date_locals(e, dates);
            }
            return;
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            type_date_locals(value, dates);
            if super::time_current::is_date_receiver(value) {
                dates.insert(name.clone());
            } else {
                dates.remove(name);
            }
            return;
        }
        ExprNode::MultiAssign { targets, value } => {
            type_date_locals(value, dates);
            for target in targets.iter() {
                if let LValue::Var { name, .. } = target {
                    dates.remove(name);
                }
            }
            return;
        }
        // A bare read, or (each value is parsed on its own) a local
        // spelled as a bare call.
        ExprNode::Var { name, .. } => {
            if e.ty.is_none() && dates.contains(name) {
                e.ty = Some(crate::ty::Ty::Date);
            }
            return;
        }
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            if e.ty.is_none() && dates.contains(method) {
                e.ty = Some(crate::ty::Ty::Date);
            }
            return;
        }
        _ => {}
    }
    let straight = matches!(&*e.node, ExprNode::Send { block: None, .. } | ExprNode::Lit { .. } | ExprNode::Const { .. } | ExprNode::Var { .. });
    if straight {
        e.node.for_each_child_mut(&mut |c| type_date_locals(c, dates));
    } else {
        // In order inside it, from what holds on entry; nothing it binds
        // survives it.
        let mut inside = dates.clone();
        e.node.for_each_child_mut(&mut |c| type_date_locals(c, &mut inside));
        forget_written(e, dates);
    }
}

/// Unbind every local `e` writes anywhere inside it.
fn forget_written(e: &Expr, dates: &mut BTreeSet<Symbol>) {
    use crate::expr::LValue;
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            dates.remove(name);
        }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Var { name, .. } = target {
                    dates.remove(name);
                }
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| forget_written(c, dates));
}

pub(super) fn walk_postorder(expr: &mut Expr, f: &mut impl FnMut(&mut Expr)) {
    expr.node.for_each_child_mut(&mut |c| walk_postorder(c, f));
    f(expr);
}
