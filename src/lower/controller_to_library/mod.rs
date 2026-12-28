//! Lower a Rails-shape `Controller` into a post-lowering `LibraryClass`
//! whose body is a flat sequence of `MethodDef`s — the universal IR
//! shape every emitter consumes (see
//! `project_universal_post_lowering_ir.md`).
//!
//! The output target is the emitted `app/controllers/<name>.rb` in the
//! spinel-shape tree: a synthesized `process_action(action_name)`
//! dispatcher that conditionally invokes before-action filters and
//! case-dispatches to per-action methods, plus the public actions and
//! the private filter targets as ordinary methods.
//!
//! What this pass does NOT do (each is a separate follow-on lowerer):
//!
//! - Action-body rewrites: `params` → `@params`, `flash` → `@flash`,
//!   polymorphic `redirect_to @x` → `redirect_to(RouteHelpers.x_path(...))`,
//!   `Article.includes(:foo).order(...)` → `.all` + in-memory sort.
//! - Implicit-render synthesis: spinel actions all carry explicit
//!   `render(Views::...)` calls; this lowering just unwraps any
//!   `respond_to` wrappers and trusts the body otherwise.
//!
//! The skeleton landed first because it surfaces the dispatcher shape
//! (the structural piece tests can pin down) without requiring every
//! body-level rewrite to be wired up at once. Body rewrites layer on
//! top by transforming each action's `body` Expr before it's hung off
//! the synthesized `MethodDef`.

mod broadcasts;
mod inertia;
mod process_action;
pub mod params;
mod params_values;
mod params_sources;
mod permit_splat;
mod rendered_html;
mod typed_update;
pub(crate) mod respond_with;
pub mod params_wrapper;
pub(crate) mod redirect_url_options;
pub mod rewrites;
pub mod util;

use crate::dialect::{
    AccessorKind, Action, Controller, ControllerBodyItem, Filter, FilterKind, LibraryClass,
    MethodDef, MethodReceiver, Param,
};
use crate::effect::EffectSet;
use crate::ingest::controller::VERIFY_AUTHENTICITY_TOKEN;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::{FnTy, Ty};
use crate::lower::controller::body::{
    has_toplevel_terminal, synthesize_deferred_implicit_render,
    unwrap_respond_to_with_format_dispatch, FormatBreadth,
};

use self::params::{helper_spec_map, ParamsSpec, ParamsSpecs};
use self::process_action::{
    dispatcher_bodies, halt_if_performed, lower_dispatcher_bodies, normalize_user_process_action,
    pick_unique_method_name, synthesize_abstract_process_action_dispatcher,
    synthesize_process_action, synthesize_process_action_entry, PreambleStmt,
    ProcessActionSuperTarget, RescueHandler, INTERNAL_PROCESS_ACTION,
    INTERNAL_PROCESS_ACTION_HOOK, ROUTED_ACTION,
};
use self::rewrites::{
    rewrite_assoc_through_parent_typed, rewrite_destroy_bang,
    rewrite_model_new_to_from_params, rewrite_update_to_typed_variant, rewrite_params,
    rewrite_redirect_to, rewrite_response_location_kwarg, rewrite_render_to_views,
    rewrite_controller_route_helpers,
};
use self::util::{ivars_in_scope, method_name_for_action, views_module_name};

/// Collect the set of action symbols on `controller` that have a
/// `*.json.jbuilder` template under the controller's view directory.
/// Empty when no jbuilder templates apply. Used to gate the implicit-
/// render dispatch synthesis.
fn json_actions_for(
    controller: &Controller,
    views: &[crate::dialect::View],
) -> crate::det::HashSet<Symbol> {
    let mut out: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    let module = match views_module_name(controller) {
        Some(m) => m,
        None => return out,
    };
    // `underscore`, not `snake_case`: a NAMESPACED controller's module
    // is `Rooms::Refreshes`, and only `underscore` turns that into the
    // `rooms/refreshes` a view name is keyed by — `snake_case` leaves
    // the `::` and the prefix matched nothing, so every namespaced
    // controller's json/turbo_stream templates were invisible and its
    // action fell through to the html branch and MissingTemplate.
    let dir = crate::naming::underscore(&module);
    let prefix = format!("{dir}/");
    for v in views {
        if v.format.as_str() != "json" {
            continue;
        }
        let name = v.name.as_str();
        if let Some(stem) = name.strip_prefix(&prefix) {
            // Partials (`_article`) shouldn't count as implicit-
            // render actions; they're rendered via `partial!` from
            // other templates, not from controller dispatch.
            if !stem.starts_with('_') {
                out.insert(Symbol::from(stem));
            }
        }
    }
    out
}

/// Each action's templates in the TEXT formats the implicit render
/// negotiates beyond html and json, in test order: `turbo_stream`, then
/// `js`, then `md`. Same scan `json_actions_for` does for jbuilder.
///
/// Turbo negotiates `text/vnd.turbo-stream.html` on a form submission
/// and Rails renders `<action>.turbo_stream.erb` for it; without the
/// dispatch, an action whose ONLY template is the turbo_stream one falls
/// through to the html branch and raises MissingTemplate (campfire's
/// `MessagesController#create` has no `create.html.erb` at all).
///
/// `js` is the service worker: `navigator.serviceWorker.register(
/// "/service-worker.js")` asks for format js and Rails renders campfire's
/// raw `pwa/service_worker.js`. Without the arm the action had no
/// template for html and answered an empty 204, which the browser
/// refuses to register — so no push subscription could ever start.
type TextFormatActions = crate::det::HashMap<Symbol, Vec<&'static str>>;

fn text_format_actions_for(controller: &Controller, views: &[crate::dialect::View]) -> TextFormatActions {
    let mut out = TextFormatActions::default();
    let module = match views_module_name(controller) {
        Some(m) => m,
        None => return out,
    };
    // See `json_actions_for`: `underscore` is what a namespaced
    // controller's module has to go through to match a view name.
    let dir = crate::naming::underscore(&module);
    let prefix = format!("{dir}/");
    for fmt in ["turbo_stream", "js", "md", "atom"] {
        for v in views {
            if v.format.as_str() != fmt || v.jbuilder {
                continue;
            }
            if let Some(stem) = v.name.as_str().strip_prefix(&prefix) {
                if !stem.starts_with('_') {
                    let fmts = out.entry(Symbol::from(stem)).or_default();
                    if !fmts.contains(&fmt) {
                        fmts.push(fmt);
                    }
                }
            }
        }
    }
    out
}

/// `(view-module, action-stem) -> ViewArgs` for the render rewrite.
/// Built once from the app's views; see `action_view_ivar_map`.
type PartialMap = crate::det::HashMap<
    (String, String),
    crate::lower::view_to_library::PartialCallContract,
>;
thread_local! {
    static LAYOUT_READS_ACTION_NAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

type ViewIvarMap =
    crate::det::HashMap<(String, String), crate::lower::view_to_library::ViewArgs>;

/// Bulk entry point: lower every controller against a shared class
/// registry so cross-controller / model / view dispatch types
/// correctly. Builds methods for each controller, constructs a
/// per-controller ClassInfo, then runs the body-typer with the merged
/// registry (caller-supplied `extras` plus self-derived entries).
///
/// `extras` typically carries the model + view ClassInfos so calls
/// like `Article.find(...)` and `Views::Articles.index(...)` from
/// action bodies type through the same path the model lowerer uses.
pub fn lower_controllers_to_library_classes(
    controllers: &[Controller],
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
) -> Vec<LibraryClass> {
    lower_controllers_with_arel_and_views(controllers, extras, None, &[])
}

/// Variant that also accepts the app `Schema`. When provided, the
/// Arel pass runs over each typed action body, lifting statically-
/// resolvable AR call chains (`Article.includes(:c).order(col: :dir)`)
/// into inline SELECT/hydrate expansions over the `Db` primitive
/// surface. The legacy `rewrite_drop_includes` +
/// `rewrite_order_to_sort_by` then run as a fallback for chains
/// Arel doesn't recognize. See project_arel_compile_time_first.md.
///
/// `schema` None preserves legacy-only behavior — used by callers
/// that don't need the SQL-level chain emission (tests, dump_ir).
pub fn lower_controllers_with_arel(
    controllers: &[Controller],
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
    schema: Option<&crate::schema::Schema>,
) -> Vec<LibraryClass> {
    lower_controllers_with_arel_and_views(controllers, extras, schema, &[])
}

/// Variant of `lower_controllers_with_arel` that also accepts the
/// app's `views` slice. The view list is scanned for
/// `*.json.jbuilder` templates so each controller's implicit-render
/// path can synthesize a format dispatch when the corresponding
/// `<action>.json.jbuilder` exists. Without this, `GET
/// /articles.json` would render html instead of the jbuilder
/// template.
pub fn lower_controllers_with_arel_and_views(
    controllers: &[Controller],
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
    schema: Option<&crate::schema::Schema>,
    views: &[crate::dialect::View],
) -> Vec<LibraryClass> {
    lower_controllers_with_arel_views_and_assocs(controllers, extras, schema, views, &[], None)
}

/// As `lower_controllers_with_arel_and_views`, plus the app's
/// association graph so action-body `includes(:assoc)` chains lower to
/// eager-load preloads (issue #27). The 4-arg wrapper passes an empty
/// graph, preserving the legacy drop-includes behavior for callers that
/// haven't wired the graph yet.
pub fn lower_controllers_with_arel_views_and_assocs(
    controllers: &[Controller],
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
    schema: Option<&crate::schema::Schema>,
    views: &[crate::dialect::View],
    assocs: &[crate::lower::model_associations::AssociationEdge],
    route_slugs: Option<&crate::lower::route_slugs::RouteSlugs>,
) -> Vec<LibraryClass> {
    let route_id_segments = route_slugs.map(|slugs| &slugs.segments);
    lower_controllers_with_arel_views_assocs_and_routes(
        controllers,
        extras,
        LowerControllerOptions { schema, views, assocs, route_id_segments, route_slugs, ..Default::default() },
    )
}

/// As `lower_controllers_with_arel_views_and_assocs`, plus a per-controller
/// map of route-reachable action names. When supplied, a public controller
/// method is treated as a routable action (implicit render + `process_action`
/// dispatch) ONLY if a route reaches it; other public methods are emitted as
/// plain helper methods (no implicit render). This is what lets a base
/// controller's `helper_method` / filter methods (e.g.
/// `ApplicationController#tags_filtered_by_cookie`) keep their real return
/// value instead of being clobbered by a synthesized `render`. `None`
/// preserves the legacy "every public method is an action" behavior for
/// callers that haven't wired routes yet.
/// The optional, feature-gated inputs to
/// [`lower_controllers_with_arel_views_assocs_and_routes`]. Each field
/// defaults to "feature off" (empty slice / `None` / `false`), matching
/// the legacy behavior the telescoping wrappers preserve — so a caller
/// wiring only some features writes `LowerControllerOptions { schema,
/// views, ..Default::default() }` instead of trailing `&[], None, false`
/// positional args.
#[derive(Default)]
pub struct LowerControllerOptions<'a> {
    /// Ruby-family nullable read values; strict-target defaults stay unchanged.
    pub ruby_read_values: bool,
    /// Carry non-scalar permitted keys (`k: [[:a]]`, `k: {}`) as
    /// `Roundhouse::ParamValue` members read by `Params.nested` (ruby
    /// family); elsewhere they are dropped with a warning.
    pub carry_nested_params: bool,
    /// On CRuby/JRuby, preserve `nil` for unprovided keys on typed `<X>Params`
    /// classes (`[]`, `to_h`, `key?`/`has_key?`/`include?`, `empty?`) and keep
    /// `params[:field]` bracket reads instead of rewriting them to `params.field`.
    pub preserve_nil_params_index: bool,
    /// The selected Db shim supports typed positional binds for read predicates.
    pub param_binds: bool,
    /// App `Schema` — enables the Arel SQL-chain lowering pass.
    pub schema: Option<&'a crate::schema::Schema>,
    /// App views — scanned for `*.json.jbuilder` format dispatch and the
    /// view↔controller ivar contract.
    pub views: &'a [crate::dialect::View],
    /// App library classes — used to resolve controller-side partial
    /// render contracts.
    pub library_classes: &'a [crate::dialect::LibraryClass],
    /// Source singleton ownership, including extensions and retained hooks.
    pub finder_classes: Option<&'a crate::det::HashMap<ClassId, crate::analyze::ClassInfo>>,
    /// Association graph — lowers `includes(:assoc)` to eager-load
    /// preloads (issue #27).
    pub assocs: &'a [crate::lower::model_associations::AssociationEdge],
    /// Per-controller route-reachable action names. `Some` restricts
    /// implicit-render/dispatch to routed actions; `None` is legacy
    /// "every public method is an action."
    pub routed_by_controller:
        Option<&'a crate::det::HashMap<ClassId, crate::det::HashSet<Symbol>>>,
    /// Whether to synthesize the full format-dispatch breadth.
    pub format_breadth: FormatBreadth,
    /// Per route helper, which positional segments are id-shaped —
    /// `crate::lower::routes::ruby_family_helper_id_segments`. Empty (the default)
    /// means the record→`.id` projection stays purely shape-directed,
    /// which is what it was before the table existed.
    pub route_id_segments: Option<&'a crate::det::HashMap<String, Vec<bool>>>,
    /// A strict target's `to_param` segments; the Ruby family's emit fills its own.
    pub route_slugs: Option<&'a crate::lower::route_slugs::RouteSlugs>,
    /// The analyzer's converged call-site param table
    /// (`App::inferred_method_params`) — types private-helper params
    /// in the built signatures. `None` (the default) pins them
    /// `untyped`, which is what every param was before the channel
    /// existed.
    pub inferred_params:
        Option<&'a crate::det::HashMap<(ClassId, Symbol), Vec<crate::ty::Ty>>>,
    /// The app's models — read for `has_one_attached` declarations, so
    /// a permitted field that is one (`:avatar`) is typed as an
    /// uploaded file on the synthesized params class
    /// (`ParamsSpecs::mark_file_fields`). Empty (the default) types
    /// every field a String, which is what it was before.
    pub models: &'a [crate::dialect::Model],
    /// `App::wrap_parameters_by_default` - Rails' ParamsWrapper default
    /// for every controller. Read only when the tree
    /// `FormatBreadth::wraps_json_params`.
    pub wrap_parameters_by_default: bool,
    /// The app bundles jbuilder (its `Gemfile.lock`, and not `require: false` in its Gemfile), so
    /// `ActionController::API` renders views: jbuilder's railtie includes `ActionView::Rendering` there.
    /// `None` without a lockfile: any `.jbuilder` view answers.
    pub jbuilder_loaded: Option<bool>,
    /// `App::concern_spliced_actions`: per controller, the methods the
    /// ingest copied in from included modules. They count as defined
    /// for the missing-action check (`missing_action_check`). `None`
    /// (the default) leaves the check off, which is what every caller
    /// without routes gets anyway.
    pub concern_spliced_actions: Option<
        &'a crate::det::HashMap<ClassId, crate::det::HashMap<Symbol, ClassId>>,
    >,
}

/// The ivars the controller lowering itself writes for the runtime's own
/// state: bare `params` / `flash` / `session` become `@params` /
/// `@flash` / `@session`, and the render rewrite passes `@flash[:notice]`
/// to every view. They are the runtime's, not the app's.
pub(crate) const FRAMEWORK_IVARS: [&str; 3] = ["params", "flash", "session"];

pub fn lower_controllers_with_arel_views_assocs_and_routes(
    controllers: &[Controller],
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
    opts: LowerControllerOptions,
) -> Vec<LibraryClass> {
    lower_controllers_with_arel_views_assocs_routes_and_relation_slots(
        controllers,
        extras,
        opts,
        None,
    )
}

pub(crate) fn lower_controllers_with_arel_views_assocs_routes_and_relation_slots(
    controllers: &[Controller],
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
    opts: LowerControllerOptions,
    relation_arg_slots: Option<&crate::lower::arel::RelationArgCalleeSlots>,
) -> Vec<LibraryClass> {
    let LowerControllerOptions {
        ruby_read_values,
        carry_nested_params,
        preserve_nil_params_index,
        param_binds,
        schema,
        views,
        library_classes,
        finder_classes,
        assocs,
        routed_by_controller,
        format_breadth,
        route_id_segments,
        route_slugs,
        inferred_params,
        models,
        wrap_parameters_by_default,
        concern_spliced_actions,
        jbuilder_loaded,
    } = opts;
    // `None` (every wrapper's default) means the projection stays
    // purely shape-directed — what it was before this table existed.
    let empty_segments = crate::det::HashMap::default();
    let route_id_segments = route_id_segments.unwrap_or(&empty_segments);
    // `permit(*helper)` with a helper answering a literal Symbol list is
    // the same permit written inline; inline it before anything reads
    // the permit lists (`permit_splat`).
    let responders_with_behavior = respond_with::Responders {
        with_behavior: respond_with::responders_with_behavior(library_classes),
        jbuilder_loaded: jbuilder_loaded.unwrap_or_else(|| views.iter().any(|v| v.jbuilder)),
    };
    let inlined = self::permit_splat::inline_permit_splats(controllers);
    let controllers: &[Controller] = inlined.as_deref().unwrap_or(controllers);
    // Scan source-shape action bodies for `permit(...)` declarations.
    // Each unique resource yields one `<Resource>Params` synthesized
    // class plus the (resource, fields, class_id) record we need to
    // rewrite controller bodies + register the class with the typer.
    let mut params_specs =
        self::params::collect_specs_with_strict_expect(controllers, format_breadth.json_any);
    params_specs.mark_file_fields(models);
    params_specs.carry_nested(carry_nested_params, true);
    params_specs.set_preserve_nil_index(preserve_nil_params_index);
    self::typed_update::mark_model_resources(&mut params_specs, models, schema);
    let params_lcs = self::params::synthesize_params_classes(&params_specs);
    // What `@parent.<assoc>.build` / `.find` expand to: the same
    // declarations the typed association seed reads.
    let mut assoc_registry = crate::lower::scope_chain::build_assoc_registry(models);
    assoc_registry.mark_ambiguous_from_library_classes(library_classes, None);
    let assoc_registry = if let Some(classes) = finder_classes {
        assoc_registry.with_finder_classes(classes)
    } else { assoc_registry };

    // The view↔controller ivar contract: each action view's read-ivars,
    // so the render rewrite passes `@<name>` for each (matching the view's
    // generated parameter list). See view_to_library::action_view_ivar_map.
    let view_ivars = crate::lower::view_to_library::action_view_ivar_map(views, controllers, models);
    // Not in `view_ivars`, which holds action views only: a layout reading `action_name` needs the dispatcher to set it
    // for every action, whichever layout wraps the render.
    LAYOUT_READS_ACTION_NAME.with(|c| c.set(crate::lower::view_to_library::layout_reads_action_name(views)));
    // Controller-side partial renders (`render partial: "commentbox",
    // locals: {…}`) bind against the partial's def-site parameter order.
    let partials: PartialMap =
        crate::lower::view_to_library::partial_call_contracts(views, controllers, library_classes, models);

    let mut all_methods: Vec<(Vec<MethodDef>, &Controller)> = Vec::new();
    crate::timings::phase("lower: controllers build", || {
        let mut hook_targets: crate::det::HashMap<(ClassId, String), (String, Option<String>)> =
            crate::det::HashMap::default();
        for controller in controllers {
            let json_actions = json_actions_for(controller, views);
            let text_format_actions = text_format_actions_for(controller, views);
            // `Some(map)` → this controller's routed actions (empty set if it
            // has no routes, e.g. a base controller → all publics are helpers).
            // `None` → legacy: every public method is an action.
            let routed = routed_by_controller
                .map(|m| m.get(&controller.name).cloned().unwrap_or_default());
            // Rails' ParamsWrapper, decided here for the whole ancestry.
            let wrapper = if format_breadth.wraps_json_params {
                self::params_wrapper::wrapper_spec(
                    controller,
                    &ancestor_chain(controller, controllers),
                    models,
                    schema,
                    wrap_parameters_by_default,
                )
            } else {
                None
            };
            let action_check = missing_action_check(
                controller,
                controllers,
                library_classes,
                concern_spliced_actions,
            );
            rewrites::clear_subclass_hook_targets();
            let methods = build_methods(controller, controllers, &params_specs, &assoc_registry, &json_actions, &text_format_actions, routed.as_ref(), &view_ivars, &partials, format_breadth, route_id_segments, inferred_params, wrapper.as_ref(), action_check.as_ref(), &responders_with_behavior);
            respond_with::report_unanswered(controller, controllers, routed_by_controller, &methods);
            for (stem, target) in rewrites::take_subclass_hook_targets() {
                hook_targets.insert((controller.name.clone(), stem), target);
            }
            all_methods.push((methods, controller));
        }
        subclass_template_hooks(&mut all_methods, controllers, &view_ivars, &partials, &hook_targets);
    });

    let mut classes: crate::det::HashMap<ClassId, crate::analyze::ClassInfo> =
        crate::det::HashMap::default();
    // Framework runtime stubs (ViewHelpers, RouteHelpers, Inflector,
    // String, Broadcasts, FormBuilder, ErrorCollection). Same set
    // the view lowerer registers — controller actions call into the
    // same helpers (RouteHelpers.x_path from redirect_to rewrites,
    // ErrorCollection from @article.errors checks).
    crate::lower::view_to_library::insert_framework_stubs(&mut classes);
    // Self-info for each controller (its own synthesized methods).
    for (methods, controller) in &all_methods {
        let mut info = crate::analyze::ClassInfo::default();
        for m in methods {
            if let Some(sig) = &m.signature {
                match m.receiver {
                    MethodReceiver::Instance => {
                        info.instance_methods.insert(m.name.clone(), analyzed_record_return(controller, &m.name, sig));
                        info.instance_method_kinds.insert(m.name.clone(), m.kind);
                    }
                    MethodReceiver::Class => {
                        info.class_methods.insert(m.name.clone(), sig.clone());
                        info.class_method_kinds.insert(m.name.clone(), m.kind);
                    }
                }
            }
        }
        // ApplicationController baseline — render/redirect_to/head/params
        // surface in every action body, and the typer needs signatures
        // to dispatch through SelfRef.
        insert_baseline_controller_methods(&mut info);
        // Not each controller alone: an action calls the helpers its parent controller defines (`current_company`), whose
        // answers the retyping would otherwise lose.
        if let Some(parent) = controller.parent.as_ref().filter(|p| controllers.iter().any(|c| &c.name == *p)) {
            info.parent = Some(parent.clone());
        }
        // Tag baseline entries that lacked an explicit kind as Method
        // (render/redirect_to/head/params are all real method calls).
        for name in info.instance_methods.keys().cloned().collect::<Vec<_>>() {
            info.instance_method_kinds.entry(name).or_insert(AccessorKind::Method);
        }
        for name in info.class_methods.keys().cloned().collect::<Vec<_>>() {
            info.class_method_kinds.entry(name).or_insert(AccessorKind::Method);
        }
        classes.insert(controller.name.clone(), info);
    }
    for (id, info) in extras {
        classes.insert(id, info);
    }
    // Register synthesized Params classes AFTER `extras` so the full
    // synthesized surface (`from_raw`, `to_h`, `to_hash`, `slice`, …) wins
    // over any minimal `<Resource>Params` stub carried from `model_registry`.
    for params_lc in &params_lcs {
        classes.insert(params_lc.name.clone(), self::params::params_class_info(params_lc));
    }

    // Jbuilder LCs (`Views::Articles.<action>_json`). The
    // respond_to-flattener inserts Sends to these into action bodies;
    // without them in the typing registry the body-typer leaves the
    // calls as TyVar and the typing-residual gate trips. Registered
    // AFTER `extras` so the existing `Views::Articles` entry (from
    // view_to_library, with `show`/`index`/`new`/`edit`) gets the
    // `_json` siblings merged in rather than overwritten.
    // Signatures only — body typing belongs to the jbuilder lowerer,
    // which dump_ir / emit already ran (or will run) separately.
    let app_stub = crate::App::new();
    crate::timings::phase("lower: controllers jbuilder sigs", || {
        for lc in crate::lower::jbuilder_signature_classes(views, &app_stub) {
        let info = classes.entry(lc.name.clone()).or_default();
        for m in lc.methods() {
            if let Some(sig) = &m.signature {
                if matches!(m.receiver, MethodReceiver::Class) {
                    info.class_methods.insert(m.name.clone(), sig.clone());
                    info.class_method_kinds.insert(m.name.clone(), m.kind);
                } else {
                    info.instance_methods.insert(m.name.clone(), sig.clone());
                    info.instance_method_kinds.insert(m.name.clone(), m.kind);
                }
            }
        }
        // Last-segment alias for the typer's bare-Const resolver.
        let raw = lc.name.0.as_str();
        let last = raw.rsplit("::").next().unwrap_or(raw).to_string();
        if last != raw {
            let alias_id = ClassId(Symbol::from(last));
            let entry = classes.entry(alias_id).or_default();
            for m in lc.methods() {
                if let Some(sig) = &m.signature {
                    if matches!(m.receiver, MethodReceiver::Class) {
                        entry.class_methods.insert(m.name.clone(), sig.clone());
                        entry.class_method_kinds.insert(m.name.clone(), m.kind);
                    } else {
                        entry.instance_methods.insert(m.name.clone(), sig.clone());
                        entry.instance_method_kinds.insert(m.name.clone(), m.kind);
                    }
                }
            }
        }
        }
    });

    // Ivar bindings: `@params` is framework-guaranteed (the lowerer
    // itself rewrites bare `params` → `@params` in action bodies, so
    // every controller has it; the dispatcher sets it to the raw
    // request-parsed Hash). This isn't a naming heuristic — it's a
    // fact about the framework that the lowerer KNOWS because it
    // produced the @params reference.
    //
    // Other ivars (`@article`, `@articles`, `@comment`, ...) come
    // from inlined filter bodies: when `set_article` runs
    // `@article = Article.find(@params[:id].to_i)` at the top of
    // an action, the body-typer's Seq walk picks it up and
    // propagates the type to downstream reads. No naming guess.
    let mut framework_ivars: crate::det::HashMap<Symbol, Ty> =
        crate::det::HashMap::default();
    framework_ivars.insert(
        Symbol::from(FRAMEWORK_IVARS[0]),
        Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(Ty::Untyped),
        },
    );
    // `@flash` is also framework-guaranteed: the render-rewrite emits
    // `@flash[:notice]` / `@flash[:alert]` as args to every Views
    // call, and `redirect_to`'s lowering writes `@flash[:notice] = …`
    // when the source had `notice: …`. Per Phase 2.5(b) the runtime
    // class is `ActionDispatch::Flash` (typed `notice`/`alert` fields
    // + HWIA-shape shims); type `@flash` as Flash so `@flash[:k]`
    // routes through `Flash#[]` for typed targets.
    framework_ivars.insert(
        Symbol::from(FRAMEWORK_IVARS[1]),
        Ty::Class {
            id: ClassId(Symbol::from("ActionDispatch::Flash")),
            args: vec![].into(),
        },
    );
    // `@session` ditto — per Phase 2.5(b), typed as the per-app
    // ActionDispatch::Session struct (empty for real-blog, HWIA-shape
    // shims preserved on the class for cross-target tests).
    framework_ivars.insert(
        Symbol::from(FRAMEWORK_IVARS[2]),
        Ty::Class {
            id: ClassId(Symbol::from("ActionDispatch::Session")),
            args: vec![].into(),
        },
    );

    debug_assert_eq!(framework_ivars.len(), FRAMEWORK_IVARS.len());

    // Every relation-RETURNING class method the app registers — its
    // `scope` declarations plus the class methods whose body tail is a
    // query chain. Read off the analyzer's registry rather than
    // restated, so "what refines a relation" has one answer.
    let relation_scope_names: crate::det::HashSet<Symbol> = classes
        .values()
        .flat_map(|ci| ci.class_methods.iter())
        .filter(|(_, ty)| crate::lower::arel::returns_relation(ty))
        .map(|(n, _)| n.clone())
        .collect();

    let permitted_fields = self::params::permitted_field_tys(&params_specs);
    let value_map_scalar_fields = self::params::value_map_scalar_fields(&params_specs);

    let string_enums = match schema {
        Some(schema) if ruby_read_values => crate::lower::arel::StringEnums::of_models(models, schema),
        _ => Default::default(),
    };
    let mut out = Vec::new();
    // Params classes a kept `update(<params object>)` reads `to_attrs`
    // of (`typed_update::hand_update_the_attrs`).
    let mut wants_to_attrs: std::collections::BTreeSet<ClassId> = Default::default();
    crate::timings::phase("lower: controllers type", || {
    for (mut methods, controller) in all_methods {
        // Surveyed over the WHOLE controller before any body is
        // rewritten: which of its own methods does it call and then
        // chain a relation method onto. See
        // `arel::relation_refined_method_names` for what that licenses.
        let mut refined_result_methods: crate::det::HashSet<Symbol> =
            Default::default();
        for m in &methods {
            crate::lower::arel::relation_refined_method_names(
                &m.body,
                &relation_scope_names,
                &mut refined_result_methods,
            );
        }
        for method in &mut methods {
            if method.receiver == MethodReceiver::Class
                && controller.class_methods().any(|m| m.name == method.name)
            {
                // The analyzer typed these against class-object state.
                // Controller action rewrites and framework instance ivar
                // seeding do not apply to this separate receiver domain.
                // Class-side helper clones still need the instance pipeline.
                continue;
            }
            // Not the framework's alone: an ivar a filter writes that is not spliced into this body (one whose target
            // returns early stays a preamble call) was typed by the analyzer from the filter's binding, and retyping
            // from scratch would leave every read of it unresolved. One that only the template reads takes its type
            // from the template.
            let mut method_ivars = with_analyzed_ivar_reads(&framework_ivars, &method.body);
            seed_ivars_only_a_template_reads(&method.body, &classes, &mut method_ivars);
            crate::lower::typing::type_method_body(method, &classes, &method_ivars);
            // Bracket, broadcast, and arel all need the first typing
            // pass and do not consume each other's newly-stamped types,
            // so they share one follow-up type when any of them fires.
            let bracket_rewritten = self::params::rewrite_typed_bracket_to_field_in_place(
                &mut method.body, &permitted_fields, preserve_nil_params_index,
            );
            let mut rewritten = bracket_rewritten;
            rewritten |= self::broadcasts::rewrite_broadcast_to_in_place(
                &mut method.body,
                views_module_name(controller).as_deref(),
                &partials,
            );
            let refined_across_methods = refined_result_methods.contains(&method.name);
            if let Some(schema) = schema {
                if !refined_across_methods {
                    let default_slots = crate::lower::arel::RelationArgCalleeSlots::default();
                    let arg_slots = relation_arg_slots.unwrap_or(&default_slots);
                    rewritten |= crate::lower::arel::rewrite_arel_in_expr_with_ruby_values_and_arg_slots(
                        &mut method.body, schema, &classes, assocs, ruby_read_values.then_some(&string_enums),
                        &relation_scope_names,
                        arg_slots,
                        Some((&controller.name, method.receiver)),
                        crate::lower::arel::SqliteVisitor { param_binds },
                    );
                }
            }
            if rewritten {
                crate::lower::typing::type_method_body(method, &classes, &method_ivars);
            }
            if route_slugs.is_some_and(|slugs| slugs.project(&mut method.body)) {
                crate::lower::typing::type_method_body(method, &classes, &method_ivars);
            }
            // `helper[:field].humanize` was an untyped read when the
            // String inflections were grounded; the bracket rewrite just
            // made it `helper.field`, a String. Ground them now, then type
            // the grounded calls. A class that keeps its value map keeps
            // the `[]` read (nil when the key is absent): an inflection on
            // it reads it through the class's String check first.
            let value_map_typed = self::params::guard_value_map_string_receivers_in_place(
                &mut method.body, &value_map_scalar_fields,
            );
            if bracket_rewritten || value_map_typed {
                let grounded = crate::lower::string_core_ext::ground_in_place(&mut method.body);
                if grounded || value_map_typed {
                    crate::lower::typing::type_method_body(method, &classes, &method_ivars);
                }
            }
        }
        // After every body is typed: a helper's answer is its body's
        // type, which its declared signature does not say
        // (`permitted.to_h.except(:k)` is still declared the params class).
        self::typed_update::record_to_attrs_demand(&mut methods, &params_specs, &mut wants_to_attrs);
        methods.extend(collect_attr_accessor_methods(controller));
        apply_alias_methods(controller, &mut methods);
        apply_undef_methods(controller, &mut methods);
        let mut lc = LibraryClass {
            parent: controller.parent.clone(),
            parent_span: controller.parent_span,
            ran: {
                let mut ran = class_variables(controller);
                ran.add_constants(collect_class_constants(controller));
                ran.take_calls(collect_delegate_calls(controller));
                ran
            },
            ..LibraryClass::new(controller.name.clone())
        }.with_methods(methods);
        let forwarders = crate::ingest::delegate::expand_delegates_in_class(&mut lc);
        lc.add_methods(forwarders);
        out.push(lc);
    }
    // Type-check synthesized Params class method bodies with a per-class
    // ivar map seeded from the permitted-fields list. Each `attr_reader`
    // body is `@<field>` whose type comes from this map; without the
    // seed, the typer leaves it as `TyVar(0)` and the strict residual
    // check fails.
    let mut params_lcs = params_lcs;
    self::typed_update::synthesize_demanded_to_attrs(&mut params_lcs, &params_specs, &wants_to_attrs);
    for params_lc in &mut params_lcs {
        let mut params_ivars: crate::det::HashMap<Symbol, Ty> =
            crate::det::HashMap::default();
        if let Some(crate::dialect::LibraryClassOrigin::ResourceParams { fields, .. }) =
            &params_lc.origin
        {
            for f in fields {
                params_ivars.insert(self::params::slot_name(f), Ty::Str);
                // The companion presence slot each value slot carries.
                params_ivars.insert(self::params::provided_field(f), Ty::Bool);
            }
            // The request's multiparameter record.
            params_ivars.insert(
                self::params::multiparameter_fields_field(),
                Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
            );
            params_ivars.insert(self::params::multiparameter_unsupported_field(), Ty::Bool);
        }
        for method in params_lc.methods_mut() {
            crate::lower::typing::type_method_body(method, &classes, &params_ivars);
        }
    }
    // Append synthesized Params classes after controllers. Each becomes
    // its own `app/models/<resource>_params.{rb,ts}` file via the
    // standard per-LC emit path.
    out.extend(params_lcs);
    });
    out
}

/// Single-controller entry point — kept for tests and call sites that
/// don't need cross-class typing. For whole-app emit, use
/// `lower_controllers_to_library_classes`.
pub fn lower_controller_to_library_class(controller: &Controller) -> LibraryClass {
    let specs = self::params::collect_specs(std::slice::from_ref(controller));
    // No view list in this single-controller path → empty map; the render
    // rewrite falls back to in-scope ivars (legacy behavior for tests).
    let view_ivars: ViewIvarMap = crate::det::HashMap::default();
    let partials: PartialMap = crate::det::HashMap::default();
    let mut methods = build_methods(
        controller,
        std::slice::from_ref(controller),
        &specs,
        &Default::default(),
        &crate::det::HashSet::default(),
        &TextFormatActions::default(),
        None,
        &view_ivars,
        &partials,
        FormatBreadth::NARROW,
        &crate::det::HashMap::default(),
        None,
        None,
        None,
        &respond_with::Responders { with_behavior: crate::det::HashSet::default(), jbuilder_loaded: false },
    );
    methods.extend(collect_attr_accessor_methods(controller));
    apply_alias_methods(controller, &mut methods);
    apply_undef_methods(controller, &mut methods);
    let mut lc = LibraryClass {
        parent: controller.parent.clone(),
        parent_span: controller.parent_span,
        ran: {
            let mut ran = class_variables(controller);
            ran.add_constants(collect_class_constants(controller));
            ran.take_calls(collect_delegate_calls(controller));
            ran
        },
        ..LibraryClass::new(controller.name.clone())
    }.with_methods(methods);
    let forwarders = crate::ingest::delegate::expand_delegates_in_class(&mut lc);
    lc.add_methods(forwarders);
    lc
}

fn class_variables(controller: &Controller) -> crate::class_body::ClassBody {
    let mut ran = crate::class_body::ClassBody::default();
    for item in &controller.body {
        if let ControllerBodyItem::ClassIvarInit { expr, .. } = item {
            ran.take(expr.clone());
        }
    }
    ran
}

/// Collect class-level constant definitions (`NAME = <expr>`) from a
/// controller body. They ride in as `Unknown` items wrapping an `Assign`
/// to a single-segment `Const` lvalue; everything else (filters,
/// `caches_page`, …) stays dropped. Carried onto the `LibraryClass` so
/// refs like `ApplicationController::TAG_FILTER_COOKIE` resolve.
fn collect_class_constants(controller: &Controller) -> Vec<(Symbol, Expr)> {
    let mut out = Vec::new();
    for item in &controller.body {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        if let ExprNode::Assign {
            target: crate::expr::LValue::Const { path },
            value,
        } = &*expr.node
        {
            // A proc constant that reads INSTANCE state is a filter
            // condition Rails `instance_exec`s on the controller
            // (upstream lobsters' `CACHE_PAGE = proc { @user.blank? && …
            // && clear_session_cookie? }` for `caches_page … if:
            // CACHE_PAGE`). Its consumers are the dropped class-body
            // calls, and as a class constant the body reads state from no
            // instance — spinel refuses it. Dropped with them. A body
            // that reads none (the bench copy's `proc { false }`, after
            // `bool_fold`) is an ordinary constant and stays.
            let instance_proc = match &*value.node {
                ExprNode::Lambda { body, .. } => reads_instance_state(body),
                ExprNode::Send { recv: None, method, args, block: Some(b), .. }
                    if args.is_empty() && matches!(method.as_str(), "proc" | "lambda") =>
                {
                    reads_instance_state(b)
                }
                _ => false,
            };
            if let [name] = path.as_slice() {
                if !instance_proc {
                    out.push((name.clone(), value.clone()));
                }
            }
        }
    }
    out
}

/// `delegate :a, :b, to: :assoc` calls from a controller body, as
/// `Unknown` items — the raw shape `ingest::delegate::
/// expand_delegates_in_class` expects (the same shape it reads off a
/// model or concern's `LibraryClass::ran`). A controller
/// isn't a `LibraryClass` until this exact lowering builds one, so
/// `delegate` in a controller's own body never reached that file at
/// all before: it round-tripped as `Unknown`, unconsumed, and the
/// controller emitted without the forwarder Rails' `class_eval`
/// would have defined — a receiverless call to the delegated name in
/// any action raised.
fn collect_delegate_calls(controller: &Controller) -> Vec<Expr> {
    let mut out = Vec::new();
    for item in &controller.body {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, .. } = &*expr.node else { continue };
        if method.as_str() == "delegate" {
            out.push(expr.clone());
        }
    }
    out
}

/// Pure, side-effect-free extraction of instance method names that `delegate`
/// declarations on `controller` will synthesize, used to reserve collision-free
/// internal helper names across a controller inheritance family.
fn collect_delegate_method_names(controller: &Controller) -> Vec<Symbol> {
    use crate::expr::Literal;
    let sym_or_str = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    };
    let mut out = Vec::new();
    for call in collect_delegate_calls(controller) {
        let ExprNode::Send { args, .. } = &*call.node else { continue };
        let Some(ExprNode::Hash { entries, .. }) = args.last().map(|a| &*a.node) else {
            continue;
        };
        let mut target: Option<String> = None;
        let mut prefix_target = false;
        let mut prefix_explicit: Option<String> = None;
        for (k, v) in entries {
            match sym_or_str(k).as_deref() {
                Some("to") => target = sym_or_str(v),
                Some("prefix") => match &*v.node {
                    ExprNode::Lit { value: Literal::Bool { value: true } } => {
                        prefix_target = true;
                        prefix_explicit = None;
                    }
                    ExprNode::Lit { value: Literal::Sym { value } } => {
                        prefix_target = false;
                        prefix_explicit = Some(value.as_str().to_string());
                    }
                    ExprNode::Lit { value: Literal::Str { value } } => {
                        prefix_target = false;
                        prefix_explicit = Some(value.clone());
                    }
                    _ => {
                        prefix_target = false;
                        prefix_explicit = None;
                    }
                },
                _ => {}
            }
        }
        let prefix = if let Some(p) = prefix_explicit {
            Some(p)
        } else if prefix_target {
            target.clone()
        } else {
            None
        };
        for arg in &args[..args.len().saturating_sub(1)] {
            let Some(method) = sym_or_str(arg) else { continue };
            let name = match &prefix {
                Some(p) => format!("{p}_{method}"),
                None => method,
            };
            out.push(Symbol::from(name.as_str()));
        }
    }
    out
}

/// `attr_reader`/`attr_writer`/`attr_accessor` calls from a controller
/// body → synthesized accessor `MethodDef`s — the exact treatment
/// `ingest::library_class::walk_decl_body` gives them for models and
/// concerns (surface form sacrificed for downstream uniformity; see
/// that module's `LibraryClass::methods` doc). Deferred to lowering
/// rather than typed at ingest because the output IS a `MethodDef`,
/// which a `Controller`'s own body has no slot for — only the
/// `LibraryClass` this lowering produces does.
fn collect_attr_accessor_methods(controller: &Controller) -> Vec<MethodDef> {
    use crate::expr::Literal;
    let mut out = Vec::new();
    for item in &controller.body {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        let (want_reader, want_writer) = match method.as_str() {
            "attr_reader" => (true, false),
            "attr_writer" => (false, true),
            "attr_accessor" => (true, true),
            _ => continue,
        };
        for arg in args {
            let ExprNode::Lit { value: Literal::Sym { value: name } } = &*arg.node else {
                continue;
            };
            if want_reader {
                out.push(crate::ingest::library_class::synth_attr_reader(
                    &controller.name,
                    name,
                    MethodReceiver::Instance,
                ));
            }
            if want_writer {
                out.push(crate::ingest::library_class::synth_attr_writer(
                    &controller.name,
                    name,
                    MethodReceiver::Instance,
                ));
            }
        }
    }
    out
}

/// `alias_method :new_name, :old_name` — a method named `new_name`
/// with `old_name`'s existing body and signature, resolved against
/// THIS controller's own already-built `methods` (actions and private
/// helpers alike; by the time this runs, `methods` is complete).
///
/// `old_name` not found here — inherited from a parent, or defined by
/// a spliced concern under a name this same-class-only scan can't see
/// — is a real gap, not silently accepted: Ruby resolves the alias at
/// class-body EXECUTION time, when the parent's methods already
/// exist, an ordering this pass (which only ever sees one controller's
/// own `methods`) doesn't have access to. Ledgered rather than
/// dropped so the survey names exactly which alias didn't resolve.
/// The `alias_method :new, :old` pairs in a controller's class body, in
/// declaration order, as `(new, old)`.
fn alias_method_pairs(controller: &Controller) -> Vec<(Symbol, Symbol)> {
    alias_methods(controller).map(|(new_name, old_name, _)| (new_name, old_name)).collect()
}

/// [`alias_method_pairs`] with the span of each statement (`alias_method`,
/// or the `alias` keyword, which ingest records as one).
pub(crate) fn alias_methods(controller: &Controller) -> impl Iterator<Item = (Symbol, Symbol, crate::span::Span)> + '_ {
    use crate::expr::Literal;
    let sym = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    };
    controller.body.iter().filter_map(move |item| {
        let ControllerBodyItem::Unknown { expr, .. } = item else { return None };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else {
            return None;
        };
        if method.as_str() != "alias_method" {
            return None;
        }
        let new_name = sym(args.first()?)?;
        let old_name = sym(args.get(1)?)?;
        Some((new_name, old_name, expr.span))
    })
}

/// The method `name` is in the controller itself: an alias is followed to
/// what `apply_alias_methods` copies for it.
fn own_method<'a>(controller: &'a Controller, name: &Symbol) -> Option<&'a Action> {
    let copied = alias_method_pairs(controller)
        .into_iter()
        .rev()
        .fold(name.clone(), |name, (new_name, old_name)| if new_name == name { old_name } else { name });
    [&copied, name].into_iter().find_map(|name| controller.actions().find(|a| &a.name == name))
}

fn apply_alias_methods(controller: &Controller, methods: &mut Vec<MethodDef>) {
    for (new_name, old_name) in alias_method_pairs(controller) {
        let Some(old) = methods.iter().find(|m| m.name == old_name).cloned() else {
            crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                file: controller.name.0.as_str().to_string(),
                message: format!(
                    "alias_method target not found: `:{}` names no method this controller defines itself (inherited or concern-defined; alias not created)",
                    old_name.as_str()
                ),
            });
            continue;
        };
        let mut aliased =
            crate::ingest::library_class::copy_aliased_method(&old, new_name.as_str());
        aliased.name_span = crate::span::Span::synthetic();
        methods.push(aliased);
    }
}

/// `undef_method :a, :b` — removes methods this controller itself
/// defines (its own `methods`, built above) from its output. Matches
/// only a same-class definition: Ruby's `undef_method` also blocks the
/// name from resolving through ANY ancestor, which this can't express
/// (there is no "undefined" marker in the IR to carry past this
/// point), so an inherited method of the same name — undefined in
/// Ruby, still callable here — is a documented gap, ledgered rather
/// than silently kept.
fn apply_undef_methods(controller: &Controller, methods: &mut Vec<MethodDef>) {
    use crate::expr::Literal;
    let mut names: Vec<Symbol> = Vec::new();
    for item in &controller.body {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if method.as_str() != "undef_method" {
            continue;
        }
        for arg in args {
            if let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node {
                names.push(value.clone());
            }
        }
    }
    for name in names {
        let before = methods.len();
        methods.retain(|m| m.name != name);
        if methods.len() == before {
            crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                file: controller.name.0.as_str().to_string(),
                message: format!(
                    "undef_method target not removed: `:{}` names no method this controller defines itself (inherited method stays callable; Ruby's ancestor-wide undef is not modeled)",
                    name.as_str()
                ),
            });
        }
    }
}

/// Does `body` read the receiver's state — an ivar, or an implicit-self
/// call? Kernel-ish receiverless calls a class body could also make
/// (`raise`, `format`) don't count.
fn reads_instance_state(body: &Expr) -> bool {
    let mut found = false;
    fn walk(e: &Expr, found: &mut bool) {
        match &*e.node {
            ExprNode::Ivar { .. } => *found = true,
            ExprNode::Send { recv: None, method, .. }
                if !matches!(method.as_str(), "raise" | "format" | "proc" | "lambda") =>
            {
                *found = true
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, found));
    }
    walk(body, &mut found);
    found
}

/// Define the virtual template hooks `rewrite_render_to_views` called.
///
/// A body that met `render :show` with no `show` under its own views
/// but one under an inheritor's now reads `self.__template_show_json`
/// (the hook call IS the record — nothing else has to remember it).
/// This defines the method on both sides of the inheritance: the
/// defining controller gets the raise Rails gives it, and every
/// inheritor whose views hold the template gets the `Views::…` call
/// its own `render :show` would have lowered to — through the same
/// rewrite, with the inheritor as the module, so the two never
/// disagree about a view's arguments. An inheritor without the
/// template inherits the raise, which is Rails' answer too.
///
/// Ahead of the registry that types `self` sends, so the hook call
/// resolves to a String like the `Views::…` call it replaces.
fn subclass_template_hooks(
    all_methods: &mut [(Vec<MethodDef>, &Controller)],
    controllers: &[Controller],
    view_ivars: &ViewIvarMap,
    partials: &PartialMap,
    hook_targets: &crate::det::HashMap<(ClassId, String), (String, Option<String>)>,
) {
    // (defining controller, stem, call-site span, any call passes a locals hash)
    // for every hook any body called. The call site keeps the original `render`
    // span from rewrite (`rewrites.rs`); the definer's raise reuses it so the
    // availability gate can ledger MissingTemplate instead of skipping a
    // synthetic Const while emit still writes the throw.
    let mut hooks: Vec<(ClassId, String, Span, bool)> = Vec::new();
    fn collect(e: &Expr, definer: &ClassId, hooks: &mut Vec<(ClassId, String, Span, bool)>) {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
            if args.len() <= 1 {
                if let Some(stem) = method.as_str().strip_prefix("__template_") {
                    let passes_locals = args.len() == 1;
                    if let Some(entry) =
                        hooks.iter_mut().find(|(d, s, _, _)| d == definer && s == stem)
                    {
                        entry.3 |= passes_locals;
                    } else {
                        hooks.push((definer.clone(), stem.to_string(), e.span, passes_locals));
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| collect(c, definer, hooks));
    }
    for (methods, controller) in all_methods.iter() {
        for m in methods {
            collect(&m.body, &controller.name, &mut hooks);
        }
    }
    // Aggregate reachable hooks per concrete controller and emitted hook stem
    // before generating methods so multi-level inheritance chains (e.g.
    // Base#a passing locals + Middle#b passing none + Leaf owning the view)
    // emit a single arity-compatible `__template_<stem>` per controller.
    for (methods, controller) in all_methods.iter_mut() {
        let Some(module) = views_module_name(controller) else { continue };
        let ancestors = ancestor_chain(controller, controllers);
        // (stem, is_definer, definer_call_span, any_passes_locals, resolved_target)
        let mut merged: Vec<(String, bool, Option<Span>, bool, Option<(String, Option<String>)>)> =
            Vec::new();
        for (definer, stem, call_span, passes_locals) in &hooks {
            let is_definer = controller.name == *definer;
            let inherits = ancestors.iter().any(|p| p.name == *definer);
            if !is_definer && !inherits {
                continue;
            }
            let target = hook_targets.get(&(definer.clone(), stem.clone())).cloned();
            if let Some(entry) = merged.iter_mut().find(|(s, _, _, _, _)| s == stem) {
                entry.1 |= is_definer;
                if is_definer && entry.2.is_none() {
                    entry.2 = Some(*call_span);
                }
                entry.3 |= *passes_locals;
                if entry.4.is_none() {
                    entry.4 = target;
                }
            } else {
                merged.push((
                    stem.clone(),
                    is_definer,
                    is_definer.then_some(*call_span),
                    *passes_locals,
                    target,
                ));
            }
        }
        for (stem, is_definer, definer_span, passes_locals, resolved_target) in merged {
            let hook = rewrites::subclass_template_hook_name(&stem);
            // Preserve the resolved `(template, format)` identity from the
            // originating `render` call rather than guessing format from a
            // stem suffix like `_turbo_stream` (an HTML template literally
            // named `card_turbo_stream.html.erb` must keep its template name
            // and `None` format).
            let (template, format) = resolved_target.unwrap_or_else(|| {
                if let Some((t, f)) = stem.rsplit_once('_')
                    && matches!(f, "json" | "svg" | "md" | "css" | "js" | "rss" | "atom" | "xml")
                {
                    (t.to_string(), Some(f.to_string()))
                } else {
                    (stem.clone(), None)
                }
            });
            let has_template = view_ivars.contains_key(&(module.clone(), stem.clone()));
            let body = if !has_template {
                if !is_definer {
                    continue;
                }
                let span = definer_span.unwrap_or_else(Span::synthetic);
                Expr::new(
                    span,
                    ExprNode::Raise {
                        value: Expr::new(
                            span,
                            ExprNode::Send {
                                recv: Some(rewrites::typed_exception_const(
                                    &["ActionView", "MissingTemplate"],
                                    span,
                                )),
                                method: Symbol::from("new"),
                                args: vec![Expr::new(
                                    span,
                                    ExprNode::Lit { value: Literal::Str { value: template.clone() } },
                                )],
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    },
                )
            } else {
                // `render_to_string :show, format: :json` in the
                // inheritor's own context — the rewrite's string-valued
                // arm hands back the bare `Views::…` call.
                let span = Span::synthetic();
                let mut args = vec![Expr::new(
                    span,
                    ExprNode::Lit { value: Literal::Sym { value: Symbol::from(template.as_str()) } },
                )];
                if let Some(f) = &format {
                    args.push(Expr::new(
                        span,
                        ExprNode::Hash {
                            entries: vec![(
                                Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("format") } }),
                                Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(f.as_str()) } }),
                            )],
                            kwargs: true,
                        },
                    ));
                }
                let render = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("render_to_string"),
                        args,
                        block: None,
                        parenthesized: true,
                    },
                );
                // Pass `is_action = false` so templates reading `action_name`
                // receive `self.action_name()` (the live request action)
                // rather than the hook's template stem.
                let mut lowered = rewrites::rewrite_render_to_views(
                    &render,
                    Some(&module),
                    &[],
                    view_ivars,
                    partials,
                    &template,
                    false,
                    false,
                    &[],
                    overlaid(controller, controllers),
                    &[], &[]);
                if passes_locals
                    && let Some(contract) = view_ivars.get(&(module.clone(), stem.clone()))
                    && !contract.is_jbuilder
                    && !contract.locals.is_empty()
                {
                    let tail_slots: usize = contract
                        .locals
                        .iter()
                        .map(|(_, needs_presence)| if *needs_presence { 2 } else { 1 })
                        .sum();
                    if let ExprNode::Send { args: call_args, .. } = &mut *lowered.node
                        && call_args.len() >= tail_slots
                    {
                        call_args.truncate(call_args.len() - tail_slots);
                        let locals_var = || {
                            Expr::new(
                                span,
                                ExprNode::Var {
                                    id: crate::ident::VarId(0),
                                    name: Symbol::from("__rh_locals"),
                                },
                            )
                        };
                        let locals_is_nil = || {
                            Expr::new(
                                span,
                                ExprNode::Send {
                                    recv: Some(locals_var()),
                                    method: Symbol::from("nil?"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                },
                            )
                        };
                        for (local_name, needs_presence) in &contract.locals {
                            let key_expr = Expr::new(
                                span,
                                ExprNode::Lit {
                                    value: Literal::Str { value: local_name.as_str().to_string() },
                                },
                            );
                            call_args.push(Expr::new(
                                span,
                                ExprNode::If {
                                    cond: locals_is_nil(),
                                    then_branch: Expr::new(
                                        span,
                                        ExprNode::Lit { value: Literal::Nil },
                                    ),
                                    else_branch: Expr::new(
                                        span,
                                        ExprNode::Send {
                                            recv: Some(locals_var()),
                                            method: Symbol::from("[]"),
                                            args: vec![key_expr.clone()],
                                            block: None,
                                            parenthesized: false,
                                        },
                                    ),
                                },
                            ));
                            if *needs_presence {
                                call_args.push(Expr::new(
                                    span,
                                    ExprNode::If {
                                        cond: locals_is_nil(),
                                        then_branch: Expr::new(
                                            span,
                                            ExprNode::Lit { value: Literal::Bool { value: false } },
                                        ),
                                        else_branch: Expr::new(
                                            span,
                                            ExprNode::Send {
                                                recv: Some(locals_var()),
                                                method: Symbol::from("key?"),
                                                args: vec![key_expr],
                                                block: None,
                                                parenthesized: true,
                                            },
                                        ),
                                    },
                                ));
                            }
                        }
                    }
                }
                lowered
            };
            let (params, signature) = if passes_locals {
                let params = vec![Param::with_default(
                    Symbol::from("__rh_locals"),
                    Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
                )];
                let locals_ty = Ty::Union {
                    variants: vec![
                        Ty::Hash {
                            key: std::sync::Arc::new(Ty::Str),
                            value: std::sync::Arc::new(Ty::Untyped),
                        },
                        Ty::Nil,
                    ]
                    .into(),
                };
                let sig = mark_param_kinds(
                    crate::lower::typing::fn_sig(
                        vec![(Symbol::from("__rh_locals"), locals_ty)],
                        Ty::Str,
                    ),
                    &params,
                );
                (params, Some(sig))
            } else {
                (vec![], Some(crate::lower::typing::fn_sig(vec![], Ty::Str)))
            };
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: crate::span::Span::synthetic(),
                name: hook.clone(),
                receiver: MethodReceiver::Instance,
                params,
                body,
                signature,
                effects: EffectSet::default(),
                enclosing_class: Some(controller.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
    }
}

/// The input to the missing-action check in `build_methods`: the
/// names a controller gets from included modules, which count as
/// defined beside its own and inherited public methods. These are the
/// methods the ingest spliced in from a module it could read
/// (`App::concern_spliced_actions`), on this controller and on every
/// ancestor.
///
/// `None` skips the check for this controller: its OWN class body
/// includes a module that is not among the app's library classes (a
/// gem's, or one the ingest did not read), so a routed name may be an
/// action defined there. Its unknown actions then fall through the
/// dispatcher as before. An ancestor's unreadable include does not
/// skip the check, so an action that comes ONLY from a module that
/// ApplicationController (or another ancestor) includes, and that the
/// ingest could not read, still answers 404 here where Rails would
/// dispatch it. That is the residual risk of this rule.
fn missing_action_check(
    controller: &Controller,
    all_controllers: &[Controller],
    library_classes: &[LibraryClass],
    spliced: Option<&crate::det::HashMap<ClassId, crate::det::HashMap<Symbol, ClassId>>>,
) -> Option<crate::det::HashSet<Symbol>> {
    let spliced = spliced?;
    let readable = |m: &ClassId| library_classes.iter().any(|lc| &lc.name == m);
    if crate::analyze::controller_include_groups(controller).iter().flatten().any(|m| !readable(m)) {
        return None;
    }
    let mut names = crate::det::HashSet::default();
    let chain = std::iter::once(controller).chain(ancestor_chain(controller, all_controllers));
    for c in chain {
        if let Some(methods) = spliced.get(&c.name) {
            names.extend(methods.keys().cloned());
        }
    }
    Some(names)
}

fn build_methods(
    controller: &Controller,
    all_controllers: &[Controller],
    params_specs: &ParamsSpecs,
    assocs: &crate::lower::scope_chain::AssocRegistry,
    json_actions: &crate::det::HashSet<Symbol>,
    text_format_actions: &TextFormatActions,
    routed: Option<&crate::det::HashSet<Symbol>>,
    view_ivars: &ViewIvarMap,
    partials: &PartialMap,
    // respond_to BREADTH — format.rss branches + inline `render json:`
    // preserved under the request_format dispatch. ONLY the CRuby/JRuby
    // trees pass true: the widened arms call the CRuby-overlay
    // JsonRender, which the spinel AOT compile (same emit family,
    // routed-aware too) cannot resolve. Everyone else keeps the narrow
    // html(+simple-json) flatten, emit unchanged.
    format_breadth: FormatBreadth,
    route_id_segments: &crate::det::HashMap<String, Vec<bool>>,
    inferred_params: Option<&crate::det::HashMap<(ClassId, Symbol), Vec<Ty>>>,
    // Rails' ParamsWrapper for this controller, when its requests get one.
    wrapper: Option<&self::params_wrapper::WrapperSpec>,
    action_check: Option<&crate::det::HashSet<Symbol>>,
    responders_with_behavior: &respond_with::Responders,
) -> Vec<MethodDef> {
    let mut methods: Vec<MethodDef> = controller.class_methods().cloned().collect();

    // Names this controller's ancestry DEFINES that the route-helper
    // rewrite would otherwise claim by suffix alone.
    let shadows = route_helper_shadows(controller, all_controllers);

    let (publics_all, privs) = split_public_private_actions(controller);
    let publics_all: Vec<Action> = publics_all.into_iter().cloned().collect();
    let privs: Vec<Action> = privs.into_iter().cloned().collect();
    // Params helpers resolve through Ruby's MRO: `Rooms::OpensController`
    // writes `@room.update! room_params`, and `room_params` is defined on
    // `RoomsController`. The helper→spec map behind
    // `rewrite_update_to_typed_variant` / `rewrite_model_new_to_from_params`
    // sees only the actions handed to it, so a subclass call site matched
    // nothing and kept a shape whose argument type no longer fit.
    //
    // Deliberately NOT folded into `privs`: that list is also what gets
    // EMITTED (`privs_kept`) and what filter inlining resolves against,
    // so merging inherited helpers there would emit a second copy of
    // `room_params` on every subclass. Own actions first (a subclass may
    // override), then ancestors nearest-first, deduped by name — Ruby's
    // own lookup order.
    //
    // An OVERRIDE the permit recognizer cannot read is REPLACED by the
    // ancestor's, not shadowed by it. This list feeds nothing but the
    // helper→spec map, and a subclass helper written as a bare Hash
    // declares no list of its own — campfire's
    // `Messages::Boosts::ByBotsController#boost_params` is
    // `{ content: raw_request_body }`, which mapped to no spec, so
    // `@message.boosts.create!(boost_params)` was left as a call to
    // `create!` on the Array the association reader answers with.
    // `inherited_params_spec` already makes exactly this judgement for
    // the helper's own BODY (see `lower_overriding_params_helper`); this
    // is the same judgement for its CALL SITES, which had none.
    let params_privs: Vec<Action> = {
        let chain = ancestor_chain(controller, all_controllers);
        // Settled = this controller's own helper declares a permit list,
        // so no ancestor can speak for it.
        let settled: crate::det::HashSet<Symbol> = privs
            .iter()
            .filter(|a| self::params::first_permit_in_with(&a.body, params_specs.strict_dynamic_expect).is_some())
            .map(|a| a.name.clone())
            .collect();
        let mut seen: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
        let mut out = privs.clone();
        for c in chain.iter().rev() {
            let (pubs, ancestor_privs) = split_public_private_actions(c);
            for a in ancestor_privs.into_iter().chain(pubs) {
                if !a.name.as_str().ends_with("_params") {
                    continue;
                }
                if settled.contains(&a.name) || !seen.insert(a.name.clone()) {
                    continue;
                }
                match out.iter().position(|o| o.name == a.name) {
                    Some(i) => out[i] = a.clone(),
                    None => out.push(a.clone()),
                }
            }
        }
        out
    };
    let json_helpers = self::params::json_helpers_of(controller, all_controllers, params_specs);
    // With route info, a public method is a routable action only if a route
    // reaches it; the rest are helper/filter methods that must keep their
    // return value (no synthesized render) — emitted like privates. Without
    // route info, every public is an action (legacy behavior).
    let (publics, helper_publics): (Vec<Action>, Vec<Action>) = match routed {
        Some(set) => publics_all.into_iter().partition(|a| set.contains(&a.name)),
        None => (publics_all, Vec::new()),
    };
    let before_filters: Vec<&Filter> = controller
        .filters()
        .filter(|f| matches!(f.kind, FilterKind::Before))
        .collect();

    // Inline before_action filter bodies into each action that
    // fires them. This pushes the assignment to `@article` (etc) into
    // the action body, where the body-typer's Seq walk picks it up
    // and types subsequent reads correctly. Self-describing IR — no
    // convention-based ivar naming heuristic needed downstream.
    // Order safety is decided ONCE per controller — see
    // `own_filter_inlining_is_ordered`. When it declines, every own
    // filter falls through to the preamble, which emits them in
    // declaration order.
    //
    // Actions this controller reaches only through its parent. Rails
    // dispatches them; the `case` in `synthesize_process_action` has to
    // carry an arm or they fall off the end and answer 200. Nearest
    // ancestor wins, and anything this controller defines itself (public
    // OR private — a private override is still the method Ruby finds)
    // is not inherited.
    let own_names: crate::det::HashSet<Symbol> =
        controller.actions().map(|a| a.name.clone()).collect();
    // The ROUTES decide, not visibility. "Public" in this IR means
    // "declared above the `private` marker", and lobsters'
    // ApplicationController declares `authenticate_user`,
    // `require_logged_in_user` and a dozen other FILTER TARGETS that
    // way — gating on visibility put a dispatch arm for every one of
    // them into 25 controllers. An action is what the router can send
    // here; anything else is a method that happens to be public.
    //
    // `routed` is this controller's routed action names, already
    // plumbed here for the format dispatch. `None` means the caller had
    // no route table, and then nothing is inherited — declining is the
    // previous behavior, and guessing without the router is what put
    // `when :authenticate_user` in 25 files.
    let mut inherited: Vec<Symbol> = Vec::new();
    if let Some(routed) = routed {
        let mut seen: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
        for ancestor in ancestor_chain(controller, all_controllers).iter().rev() {
            let (ancestor_pubs, _) = split_public_private_actions(ancestor);
            for a in ancestor_pubs {
                if !routed.contains(&a.name)
                    || own_names.contains(&a.name)
                    || !seen.insert(a.name.clone())
                {
                    continue;
                }
                inherited.push(a.name.clone());
            }
        }
    }
    inherited.sort_by(|a, b| a.as_str().cmp(b.as_str()));

    // Nor in a controller another controller inherits from: the subclass
    // inherits the action with the filter already spliced in, runs the
    // same filter again from its own chain, and the splice is the parent's
    // target even where the subclass overrides it (#2688).
    // Nor in a controller that dispatches inherited actions: inlining only
    // reaches own `publics`, so an inherited action (such as `HealthController
    // < Rails::HealthController` inheriting `#show`) would miss own filters.
    let has_descendants = has_subclasses(controller, all_controllers);
    // Nor behind a user `process_action` hook: it can hand `super` another action, while Rails still selects the
    // filters by the routed one, so a filter spliced into the routed action's body would not run.
    // Only a hook that may hand super another action keeps its own filters out of the bodies; one that passes the
    // routed action on keeps the splice, which runs inside an earlier around callback as Rails runs it.
    let pa_hooked = std::iter::once(controller)
        .chain(ancestor_chain(controller, all_controllers))
        .any(|c| {
            c.actions().any(|a| {
                let first = a.params.fields.keys().next().or_else(|| a.opt_params.first().map(|(n, _)| n));
                let defaults: Vec<&Expr> = a
                    .opt_params
                    .iter()
                    .map(|(_, d)| d)
                    .chain(a.kw_params.iter().filter_map(|(_, d)| d.as_ref()))
                    .collect();
                a.name.as_str() == "process_action" && process_action::hook_may_redirect(&a.body, first, &defaults)
            })
        });
    let inlining_ordered = own_filter_inlining_is_ordered(controller, &privs)
        && !has_descendants
        && !pa_hooked
        && inherited.is_empty()
        && !spliced_halt_meets_an_after_filter(controller, all_controllers, &privs);
    let own_skipped = own_skipped_before_targets(controller);
    // `before_action :only_by_admins` that says no through
    // ApplicationController's `turn_away` has to halt too.
    let ancestors = ancestor_chain(controller, all_controllers);
    let resolve = |name: &Symbol, visit: &mut dyn FnMut(&Expr)| visit_method(controller, &ancestors, name, visit);
    let publics_inlined: Vec<Action> = publics
        .iter()
        .map(|a| {
            if inlining_ordered {
                inline_before_filters(a, &before_filters, &privs, &own_skipped, &resolve)
            } else {
                a.clone()
            }
        })
        .collect();

    // Filter targets that are PURELY filter targets (called only via
    // before_action, never from an action body) are dead after
    // inlining — drop them from the emitted methods. Filter targets
    // that are also called from action bodies (e.g., `_params`
    // helpers — actually those don't appear in before_filters, but
    // be defensive) stay. A guarded filter (`if:`/`unless:`), or one
    // whose target returns early, is never inlined
    // (`inline_before_filters` skips it; see `filter_is_spliceable`):
    // its target is still called by name from the preamble, so it's
    // excluded here even when another, spliceable, before_action on the
    // same controller also names it.
    let called_target_names: crate::det::HashSet<&Symbol> = before_filters
        .iter()
        .filter(|f| !filter_is_spliceable(f, &privs, &own_skipped))
        .map(|f| &f.target)
        .collect();
    // A target that some method body also calls by name (a strong-params
    // helper validated up front with `before_action :widget_params` and
    // read again as `widget_params[:name]`) is still live after
    // inlining: dropping it leaves those calls dangling (NameError).
    // Every own method counts, routed or not, and so do its parameter
    // defaults. A dynamic send whose name is not a literal
    // (`send(params[:step])`) may reach any of them, so it keeps every
    // target. A handler of `rescue_from`, here or above, calls the method it
    // names or those its block does, and an alias needs the method it copies.
    let mut called_by_bodies: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    let mut sends_dynamically = false;
    for a in publics.iter().chain(helper_publics.iter()).chain(privs.iter()) {
        collect_self_send_names(&a.body, &mut called_by_bodies, &mut sends_dynamically);
        for default in a.formal_params().iter().filter_map(|p| p.default.as_ref()) {
            collect_self_send_names(default, &mut called_by_bodies, &mut sends_dynamically);
        }
    }
    for handler in collect_rescue_handlers(controller, all_controllers, format_breadth) {
        collect_self_send_names(&handler.body, &mut called_by_bodies, &mut sends_dynamically);
    }
    for (new_name, old_name) in alias_method_pairs(controller).into_iter().rev() {
        if called_by_bodies.contains(&new_name) {
            called_by_bodies.insert(old_name);
        }
    }
    let filter_target_names: crate::det::HashSet<&Symbol> = before_filters
        .iter()
        .map(|f| &f.target)
        .filter(|t| {
            !sends_dynamically && !called_target_names.contains(*t) && !called_by_bodies.contains(*t)
        })
        .collect();
    // A subclassed controller keeps its filter targets: descendants
    // inherit the before_action and their preambles call the target
    // BY NAME (`default_periods` in ModNotesController's dispatcher,
    // defined on ModController) — inline-and-drop would leave those
    // calls dangling. (`has_descendants`, above: it inlines nothing.)
    let privs_kept: Vec<Action> = privs
        .iter()
        .filter(|a| {
            // A target is dead only if inlining actually consumed it.
            // With inlining declined the preamble CALLS it by name.
            has_descendants || !inlining_ordered || !filter_target_names.contains(&a.name)
        })
        .cloned()
        .collect();

    // Routed actions nothing defines: no public method on this
    // controller or an ancestor (a template-only action already has a
    // synthesized method by now) and no method spliced in from an
    // included module (`missing_action_check`). Rails answers these
    // with `AbstractController::ActionNotFound` (404), which the
    // dispatcher raises and the server maps to 404. `None` skips the
    // check: the controller includes a module the ingest could not
    // read, so a routed name may be an action it cannot see.
    let mut missing: Vec<Symbol> = Vec::new();
    if let (Some(routed), Some(spliced)) = (routed, action_check) {
        let mut defined: crate::det::HashSet<Symbol> = publics_inlined
            .iter()
            .map(|a| a.name.clone())
            .chain(inherited.iter().cloned())
            .chain(spliced.iter().cloned())
            .collect();
        // `alias_method :index, :show` makes `index` a public action
        // when `show` is one. `apply_alias_methods` writes the copy
        // only after this point, so count it here. An alias of an
        // alias resolves in declaration order, as Ruby does.
        for (new_name, old_name) in alias_method_pairs(controller) {
            if defined.contains(&old_name) {
                defined.insert(new_name);
            }
        }
        missing = routed.iter().filter(|a| !defined.contains(*a)).cloned().collect();
        missing.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    }

    // Actions whose default render belongs in the dispatcher because a
    // subclass reaches this body with `super`. Empty for every
    // controller nobody subclasses that way, which is all of them
    // outside campfire's one bot controller — and an empty set leaves
    // both the bodies and the dispatcher byte-identical.
    let deferred_renders = actions_reached_by_super(controller, all_controllers);
    let mut pending_dispatcher: Option<Vec<PreambleStmt>> = None;

    if !publics_inlined.is_empty() || !inherited.is_empty() || !missing.is_empty() {
        // The before_action preamble: everything the body-inlining above
        // can't reach — inherited filters (ApplicationController's
        // `authenticate_user` firing for subclass actions), own filters
        // whose targets are defined on an ancestor, and block-form
        // filters. Same-controller private-target filters stay inlined
        // (typing seeds the action bodies); a controller with none of the
        // former gets an empty preamble and a byte-identical dispatcher.
        let mut chain = build_filter_preamble(
            controller,
            all_controllers,
            &privs,
            /*own_privs_inlined=*/ inlining_ordered,
        );
        // ParamsWrapper runs before every callback in Rails (it wraps
        // `process_action` outside them), so it leads as `Lead` — not a
        // filter `Block` with empty guards.
        if let Some(spec) = wrapper {
            chain.insert(
                0,
                PreambleStmt::Lead { body: self::params_wrapper::wrap_statement(spec) },
            );
        }
        pending_dispatcher = Some(chain);
    }

    // Actions BEFORE the dispatcher: a deferred action hands its
    // synthesized tail back here, and the dispatcher needs it. The
    // dispatcher is spliced in at index 0 afterwards so the emitted
    // method order is unchanged.
    let dispatcher_at = methods.len();
    let mut deferred_tails: crate::det::HashMap<Symbol, Expr> =
        crate::det::HashMap::default();
    for a in &publics_inlined {
        methods.push(action_to_method(
            a, controller, all_controllers, &privs, &params_privs, &json_helpers, /*is_public=*/ true,
            params_specs, assocs, json_actions,
            text_format_actions, view_ivars,
            partials, format_breadth, &shadows, route_id_segments, inferred_params,
            &deferred_renders, &mut deferred_tails, responders_with_behavior,
        ));
    }
    let has_user_pa = |c: &Controller| c.actions().any(|a| a.name.as_str() == "process_action");
    let pa_ancestors = ancestor_chain(controller, all_controllers);
    let ancestor_has_pa = pa_ancestors.iter().any(|c| has_user_pa(c));
    let self_has_pa = has_user_pa(controller);
    let has_descendants = has_subclasses(controller, all_controllers);
    let wrapped_pa = self_has_pa || ancestor_has_pa;
    let chained_pa = wrapped_pa && (ancestor_has_pa || has_descendants);

    let mut has_dispatcher = false;
    let mut dispatcher_reads_action_name = false;
    if let Some(mut chain) = pending_dispatcher {
        let mut rescues = collect_rescue_handlers(controller, all_controllers, format_breadth);
        let rescues_csrf = rescues.iter().any(|h| {
            h.classes.iter().any(|c| {
                matches!(
                    &*c.node,
                    ExprNode::Const { path }
                        if path.last().is_some_and(|s| matches!(
                            s.as_str(),
                            "InvalidAuthenticityToken"
                                | "ActionControllerError"
                                | "StandardError"
                                | "Exception"
                        ))
                )
            })
        });
        if rescues_csrf {
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: Span::synthetic(),
                name: Symbol::from("_rh_rescues_invalid_authenticity_token?"),
                receiver: MethodReceiver::Instance,
                params: Vec::new(),
                body: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
                signature: Some(crate::lower::typing::fn_sig(vec![], Ty::Bool)),
                effects: EffectSet::default(),
                enclosing_class: Some(controller.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
        // What a handler's parameter became: it holds the exception until the handler writes it.
        let rescued = [Symbol::from("__rescued")];
        lower_dispatcher_bodies(&mut chain, &mut rescues, |body| {
            lower_action_body(
                body, controller, "process_action", &privs, &params_privs, &json_helpers,
                /*is_public=*/ false, params_specs, assocs, &[], view_ivars, partials,
                format_breadth, &shadows, route_id_segments, false, false, false, None, None, &[],
                /*preserve_named_layout=*/ true, overlaid(controller, all_controllers),
                &descendant_method_names(controller, all_controllers),
                &ancestor_view_modules(controller, all_controllers), &rescued).0
        });
        // Template lowering can introduce a read of self.action_name.
        let default_render_sym = Symbol::from("default_render");
        let calls_default_render = !controller.actions().any(|a| a.name == default_render_sym)
            && controller.actions().any(|a| body_calls_method(&a.body, &default_render_sym));
        let reads = reads_action_name(
            controller,
            all_controllers,
            &dispatcher_bodies(&chain, &rescues),
            view_ivars,
            partials,
        ) || calls_default_render;
        // Behind a user hook the dispatcher's parameter is what the hook passed to `super`; selective filters read the
        // routed `action_name` instead, which the entry must then set.
        let selective = |only: &[Symbol], except: &[Symbol]| !(only.is_empty() && except.is_empty());
        let stmt_selective = |p: &PreambleStmt| match p {
            PreambleStmt::Call { filter, .. } => selective(&filter.only, &filter.except),
            PreambleStmt::Block { only, except, .. } => selective(only, except),
            PreambleStmt::Lead { .. } => false,
        };
        let reads = reads || (wrapped_pa && chain.iter().any(stmt_selective));
        dispatcher_reads_action_name = reads;
        let mut dispatcher = synthesize_process_action(
            &chain,
            &publics_inlined,
            &inherited,
            controller.name.0.clone(),
            &deferred_tails,
            &rescues,
            reads,
            &missing,
            controller.csp_header,
            /*emit_entry_guards=*/ !wrapped_pa,
            format_breadth.json_any,
        );
        // Assembly adds expressions after action lowering. Route-helper
        // rewriting is idempotent and must still cover the final dispatcher;
        // response lowering is not, so deferred action tails stay untouched.
        dispatcher.body =
            rewrite_controller_route_helpers(&dispatcher.body, &shadows, route_id_segments);
        methods.insert(dispatcher_at, dispatcher);
        has_dispatcher = true;
    }
    // The empty set for both non-public loops below: `is_public: false`
    // already suppresses the implicit render, so there is never one to
    // defer.
    let no_deferred: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    for a in &privs_kept {
        methods.push(action_to_method(
            a, controller, all_controllers, &privs, &params_privs, &json_helpers, /*is_public=*/ false,
            params_specs, assocs, json_actions,
            text_format_actions, view_ivars,
            partials, format_breadth, &shadows, route_id_segments, inferred_params,
            &no_deferred, &mut crate::det::HashMap::default(), responders_with_behavior,
        ));
    }
    // Public methods no route reaches are helpers/filters, not actions:
    // emit them verbatim (no implicit render) so callers see their real
    // return value. (Whether before_action auto-runs them is handled by
    // the filter-chain work, not here.)
    for a in &helper_publics {
        methods.push(action_to_method(
            a, controller, all_controllers, &privs, &params_privs, &json_helpers, /*is_public=*/ false,
            params_specs, assocs, json_actions,
            text_format_actions, view_ivars,
            partials, format_breadth, &shadows, route_id_segments, inferred_params,
            &no_deferred, &mut crate::det::HashMap::default(), responders_with_behavior,
        ));
    }
    let default_render_sym = Symbol::from("default_render");
    if !publics_inlined.is_empty()
        && !controller.actions().any(|a| a.name == default_render_sym)
        && controller.actions().any(|a| body_calls_method(&a.body, &default_render_sym))
    {
        methods.push(synthesize_default_render_method(
            &publics_inlined,
            controller,
            all_controllers,
            &privs,
            &params_privs,
            &json_helpers,
            params_specs,
            assocs,
            json_actions,
            text_format_actions,
            view_ivars,
            partials,
            format_breadth,
            &shadows,
            route_id_segments,
        ));
    }

    // If this controller or an ancestor defines a user `def process_action(...)`
    // hook, wire the final source-order override(s) in front of a collision-free
    // internal dispatcher so:
    // - duplicate definitions collapse to the final source definition (no duplicate RBS),
    // - missing actions fail with ActionNotFound and `action_name` is initialized
    //   before any hook runs (without being overwritten by `super(:other)`),
    // - ancestor hooks run in superclass order and enter the concrete controller's
    //   dispatcher once at the end of the chain.
    if wrapped_pa && (has_dispatcher || chained_pa) {
        let family_root = pa_ancestors.first().copied().unwrap_or(controller).name.clone();
        let mut family_names: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
        for c in all_controllers {
            let c_root = ancestor_chain(c, all_controllers)
                .first()
                .copied()
                .unwrap_or(c);
            if c_root.name == family_root {
                for a in c.actions() {
                    family_names.insert(a.name.clone());
                }
                for m in collect_attr_accessor_methods(c) {
                    if m.receiver == MethodReceiver::Instance {
                        family_names.insert(m.name);
                    }
                }
                for (new_name, _) in alias_method_pairs(c) {
                    family_names.insert(new_name);
                }
                for name in collect_delegate_method_names(c) {
                    family_names.insert(name);
                }
            }
        }
        for m in &methods {
            if m.receiver == MethodReceiver::Instance {
                family_names.insert(m.name.clone());
            }
        }
        let disp_name = pick_unique_method_name(INTERNAL_PROCESS_ACTION, &family_names);
        family_names.insert(Symbol::from(disp_name.as_str()));
        let hook_name = pick_unique_method_name(INTERNAL_PROCESS_ACTION_HOOK, &family_names);

        let last_source_span = controller
            .actions()
            .filter(|a| a.name.as_str() == "process_action")
            .map(|a| a.name_span)
            .last();
        let mut disp_idx_opt = has_dispatcher.then_some(dispatcher_at);
        let mut user_candidates: Vec<MethodDef> = Vec::new();
        let mut idx = 0usize;
        while idx < methods.len() {
            let is_disp = disp_idx_opt == Some(idx);
            if !is_disp
                && methods[idx].receiver == MethodReceiver::Instance
                && methods[idx].name.as_str() == "process_action"
            {
                user_candidates.push(methods.remove(idx));
                if let Some(d) = disp_idx_opt.as_mut() {
                    if idx < *d {
                        *d -= 1;
                    }
                }
            } else {
                idx += 1;
            }
        }
        let user_method = last_source_span
            .and_then(|span| {
                user_candidates
                    .iter()
                    .rposition(|m| m.name_span == span)
                    .map(|pos| user_candidates.remove(pos))
            })
            .or_else(|| user_candidates.pop());
        if has_dispatcher {
            let arms: crate::det::HashSet<Symbol> =
                publics_inlined.iter().map(|a| a.name.clone()).chain(inherited.iter().cloned()).collect();
            let scan = |e: &Expr| process_action::report_unrouted_super_targets(e, &arms);
            // Only the topmost hook's `super` reaches the dispatcher (a lower one's reaches its parent's hook), and
            // only its last definition is emitted; the first positional's default never runs, dispatch supplies it.
            let last_hook = |c: &Controller| c.actions().filter(|a| a.name.as_str() == "process_action").last().cloned();
            let top_at = pa_ancestors.iter().position(|anc| last_hook(anc).is_some());
            // The top hook runs only when every hook below it (middle ancestors, this controller's own) calls super.
            let reaches_top = top_at.is_some_and(|i| {
                pa_ancestors[i + 1..].iter().filter_map(|anc| last_hook(anc)).all(|a| {
                    let skip = usize::from(a.params.fields.is_empty());
                    process_action::expr_has_super(&a.body)
                        || a.opt_params.iter().skip(skip).any(|(_, d)| process_action::expr_has_super(d))
                        || a.kw_params.iter().filter_map(|(_, d)| d.as_ref()).any(process_action::expr_has_super)
                }) && user_method.as_ref().is_none_or(|u| {
                    process_action::expr_has_super(&u.body)
                        || u.params.iter().skip(1).filter_map(|p| p.default.as_ref()).any(process_action::expr_has_super)
                })
            });
            match top_at.map(|i| last_hook(pa_ancestors[i])) {
                Some(Some(a)) => {
                    if reaches_top {
                        scan(&a.body);
                        let skip = usize::from(a.params.fields.is_empty());
                        a.opt_params.iter().skip(skip).for_each(|(_, d)| scan(d));
                        a.kw_params.iter().filter_map(|(_, d)| d.as_ref()).for_each(scan);
                    }
                }
                _ => {
                    if let Some(user) = &user_method {
                        scan(&user.body);
                        user.params.iter().skip(1).filter_map(|p| p.default.as_ref()).for_each(scan);
                    }
                }
            }
        }

        if !chained_pa {
            if let (Some(disp_idx), Some(user_method)) = (disp_idx_opt, user_method) {
                methods[disp_idx].name = Symbol::from(disp_name.as_str());
                let disp_param = methods[disp_idx]
                    .params
                    .first()
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| Symbol::from("action_name"));
                let disp_mutates = methods[disp_idx].mutates_self;
                let wrapped = normalize_user_process_action(
                    user_method,
                    "process_action",
                    ProcessActionSuperTarget::Dispatcher(disp_name.as_str()),
                    &disp_param,
                    Some((&missing, &controller.name.0, dispatcher_reads_action_name)),
                    disp_mutates,
                );
                methods.insert(disp_idx, wrapped);
            }
        } else {
            let disp_mutates = disp_idx_opt.is_some_and(|i| methods[i].mutates_self);
            if let Some(disp_idx) = disp_idx_opt {
                methods[disp_idx].name = Symbol::from(disp_name.as_str());
                let entry = synthesize_process_action_entry(
                    controller.name.0.clone(),
                    hook_name.as_str(),
                    &missing,
                    dispatcher_reads_action_name,
                );
                methods.insert(disp_idx, entry);
            }
            if let Some(user_method) = user_method {
                let hook_reads = dispatcher_reads_action_name
                    || body_calls_method(&user_method.body, &Symbol::from("action_name"));
                let default_param = if hook_reads {
                    Symbol::from(ROUTED_ACTION)
                } else {
                    Symbol::from("action_name")
                };
                let super_target = if ancestor_has_pa {
                    ProcessActionSuperTarget::ParentHook
                } else {
                    ProcessActionSuperTarget::Dispatcher(disp_name.as_str())
                };
                let hook = normalize_user_process_action(
                    user_method,
                    hook_name.as_str(),
                    super_target,
                    &default_param,
                    None,
                    disp_mutates,
                );
                methods.push(hook);
                if !has_dispatcher && !ancestor_has_pa {
                    methods.push(synthesize_abstract_process_action_dispatcher(
                        controller.name.0.clone(),
                        disp_name.as_str(),
                    ));
                }
            }
        }
    }

    // `helper_method :name` exposes a controller method to templates.
    // The lowered views are module functions with no controller
    // instance, so each ARG-PURE marked method (no instance state — the
    // corpus members take the record as a parameter) also gets a
    // class-side clone; the bare view call rewrites to
    // `DomainsController.caption_of_button(domain)` via
    // helper_method_index (registered at ingest). The pure methods of
    // this controller such a helper calls are cloned with it, so the
    // clone's bare `default_room` finds a class method. Marked methods
    // that touch instance state stay instance-only — the view calls
    // them on `ActionController::Current.controller`.
    for name in class_side_clone_names(controller) {
        if let Some(m) = methods
            .iter()
            .find(|m| m.name == name && m.receiver == MethodReceiver::Instance)
        {
            let mut clone = m.clone();
            clone.receiver = MethodReceiver::Class;
            methods.push(clone);
        }
    }

    match controller_json_escape(controller, all_controllers) {
        Ok(Some(value)) => {
            let mut method = synthesize_controller_string_method(controller, "json_render_escape", "");
            method.body.node = Box::new(ExprNode::Lit { value: Literal::Bool { value } });
            method.signature = Some(crate::lower::typing::fn_sig(vec![], Ty::Bool));
            methods.push(method);
        }
        Ok(None) => {}
        Err(span) => {
            let mut d = crate::lower::residue_diagnostic("controller_render", "escape_json_responses", span,
                "controller_json_escape_not_modelled",
                "controller escape_json_responses override, inheritance interaction or statement placement is not modelled".into());
            d.severity = crate::diagnostic::Severity::Error;
            crate::emit::diagnostics::push(d);
        }
    }

    // Class-side methods are already seeded at the start of build_methods;
    // do not append them again (duplicate defs break several emitters).

    // Specialize `controller_name` / `controller_path` as string
    // literals so Base does not need `self.class.to_s` reflection or
    // an ActiveSupport char-walk that several AOT string emits cannot
    // host yet.
    // Not over the app's own (`def controller_name = params[:controller].camelize`), nor below one it inherits.
    for (name, value) in [
        ("controller_name", crate::analyze::controller_name_of(&controller.name)),
        ("controller_path", crate::analyze::controller_view_prefix(&controller.name)),
    ] {
        let own = |c: &Controller| c.actions().any(|a| a.name.as_str() == name);
        if !own(controller) && !ancestor_chain(controller, all_controllers).into_iter().any(own) {
            methods.push(synthesize_controller_string_method(controller, name, &value));
        }
    }

    methods
}

/// Class-attribute inheritance is represented by an ordinary virtual instance
/// hook. Only unconditional literal writes and literal class predicates are
/// established here; unknown class-body execution is a named refusal.
fn controller_json_escape(controller: &Controller, all: &[Controller]) -> Result<Option<bool>, Span> {
    fn boolean(e: &Expr) -> Option<bool> {
        match &*e.node {
            ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
            ExprNode::Return { value } => boolean(value),
            ExprNode::Seq { exprs } if exprs.len() == 1 => boolean(&exprs[0]),
            _ => None,
        }
    }
    fn write(e: &Expr) -> Option<&Expr> {
        match &*e.node {
            ExprNode::Assign { target: crate::expr::LValue::Attr { recv, name }, value }
                if name.as_str() == "escape_json_responses" && matches!(&*recv.node, ExprNode::SelfRef) => Some(value),
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                if method.as_str() == "escape_json_responses=" && matches!(&*recv.node, ExprNode::SelfRef) && args.len() == 1 => Some(&args[0]),
            _ => None,
        }
    }
    fn contains_write(e: &Expr) -> bool {
        if write(e).is_some() { return true; }
        let mut found = false;
        e.node.for_each_child(&mut |c| { found |= contains_write(c); });
        found
    }
    let mut assigned = None;
    let mut getter = None;
    let mut predicate = None;
    for item in &controller.body {
        match item {
            ControllerBodyItem::ClassMethod { method, .. } if method.name.as_str() == "escape_json_responses=" => return Err(method.body.span),
            ControllerBodyItem::ClassMethod { method, .. }
                if matches!(method.name.as_str(), "escape_json_responses" | "escape_json_responses?") => {
                if !method.params.is_empty() || method.block_param.is_some() || method.has_anonymous_block { return Err(method.body.span); }
                let value = boolean(&method.body).ok_or(method.body.span)?;
                if method.name.as_str().ends_with('?') { predicate = Some(value); }
                else { getter = Some(value); }
            }
            ControllerBodyItem::Unknown { expr, .. } => {
                if let Some(value) = write(expr) { assigned = Some(boolean(value).ok_or(expr.span)?); }
                else if contains_write(expr) { return Err(expr.span); }
            }
            ControllerBodyItem::Action { action, .. } if action.name.as_str() == "json_render_escape" => return Err(action.body.span),
            _ => {}
        }
    }
    if predicate.is_none() && (assigned.is_some() || getter.is_some())
        && ancestor_chain(controller, all).iter().any(|parent| parent.class_methods().any(|m|
            matches!(m.name.as_str(), "escape_json_responses" | "escape_json_responses?")))
    {
        return Err(controller_provenance_span(controller).unwrap_or_default());
    }
    Ok(predicate.or(getter).or(assigned))
}

/// A real span in this controller's source file — same provenance rule
/// as `process_action` (first action body), with fallbacks for
/// action-less bases like `ApplicationController` (superclass path,
/// then any non-synthetic body item). Whole-cloth AOT literals must
/// not leave `Span::synthetic` in lowered controller method bodies.
fn controller_provenance_span(controller: &Controller) -> Option<Span> {
    for action in controller.actions() {
        if !action.body.span.is_synthetic() {
            return Some(action.body.span);
        }
    }
    if !controller.parent_span.is_synthetic() {
        return Some(controller.parent_span);
    }
    for item in &controller.body {
        let span = match item {
            ControllerBodyItem::Action { action, .. } => action.body.span,
            ControllerBodyItem::ClassMethod { method, .. } => method.body.span,
            ControllerBodyItem::ClassIvarInit { expr, .. }
            | ControllerBodyItem::Unknown { expr, .. } => expr.span,
            ControllerBodyItem::Filter { .. } | ControllerBodyItem::PrivateMarker { .. } => {
                continue;
            }
        };
        if !span.is_synthetic() {
            return Some(span);
        }
    }
    None
}

/// Instance method returning a String literal — AOT-safe override of
/// Base's `controller_name` / `controller_path`.
fn synthesize_controller_string_method(
    controller: &Controller,
    name: &str,
    value: &str,
) -> MethodDef {
    let mut body = Expr::new(
        Span::synthetic(),
        ExprNode::Lit {
            value: Literal::Str {
                value: value.to_string(),
            },
        },
    );
    // Attribute the literal to controller source (not synthetic) so
    // span-preservation gates and LSP provenance stay honest.
    if let Some(span) = controller_provenance_span(controller) {
        body.inherit_span(span);
    }
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Instance,
        params: vec![],
        body,
        signature: Some(crate::lower::typing::fn_sig(vec![], Ty::Str)),
        effects: EffectSet::default(),
        enclosing_class: Some(controller.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// Names a controller marks with `helper_method :x` whose method body
/// is pure over its arguments - the set the view-call rewrite and the
/// class-side clone above serve. Shared with ingest, which registers
/// these in `app.helper_method_index` from the controller as written
/// and asks again once its concerns are spliced in, the controller the
/// clone above is made from: a name only the first answer holds is
/// dropped (`reconcile_controller_helper_methods`), or the view would
/// call a clone nobody made.
///
/// Pure means it touches no instance state - see
/// `class_side_safe_methods`. In Rails a helper method runs on the
/// controller that handles the request; a class-side clone has no
/// request and lives as long as the process, so a clone of an
/// `authenticated?` that reads `session[:authenticated_at]` read
/// `session` off the class, which no target can compile, and a clone of
/// `@current_account ||= Account.find_by(slug: Current.slug)` memoized
/// on the CLASS: the first request's account answered every later
/// request.
pub(crate) fn controller_helper_method_names(controller: &Controller) -> Vec<Symbol> {
    let safe = class_side_safe_methods(controller);
    let mut marked = helper_method_marked_names(controller);
    marked.retain(|name| safe.contains_key(name));
    marked
}

/// The methods the class-side clones need: the pure `helper_method`
/// names and every method of this controller they reach by a bare
/// call. A pure `last_room_visited` that calls `default_room` is cloned
/// together with `default_room`, or the clone would call a class method
/// nobody defined. Each callee is pure itself - a call to an impure one
/// made the caller impure.
fn class_side_clone_names(controller: &Controller) -> Vec<Symbol> {
    let safe = class_side_safe_methods(controller);
    let mut out = controller_helper_method_names(controller);
    let mut i = 0;
    while i < out.len() {
        if let Some(calls) = safe.get(&out[i]) {
            for callee in calls {
                if !out.contains(callee) {
                    out.push(callee.clone());
                }
            }
        }
        i += 1;
    }
    out
}

pub(crate) fn helper_method_marked_names(controller: &Controller) -> Vec<Symbol> {
    let mut marked: Vec<Symbol> = Vec::new();
    for item in &controller.body {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "helper_method" {
            continue;
        }
        for arg in args {
            if let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node {
                marked.push(value.clone());
            }
        }
    }
    marked
}

/// This controller's instance methods that may run on the class, each
/// with the methods of this controller it calls bare. A method is safe
/// when nothing in it needs the controller instance:
///
/// - no ivar read or write. `@x ||= expr`, `@x = expr` and `@x += 1`
///   write through an `LValue::Ivar` the child walk never visits, and
///   a clone of a memoizing helper keeps its value on the class across
///   requests;
/// - no `self` except as the receiver of a call, no `super` and no
///   `method(:x)` without a receiver: on the class side `self` is the
///   class (`self.class` answers `Class`), and the parent has no
///   class-side counterpart to `super` into;
/// - every bare call (or `self.x` call) names a Kernel function or a
///   method of this controller that is safe itself. Request state
///   (`session`, `params`, `cookies`, ...), framework instance methods
///   (`redirect_to`, `t`, `url_for`, ...) and methods inherited from a
///   parent controller (or a concern, until the splice copies them in)
///   are not visible here and count as instance state: such a helper
///   stays on the instance, where the view reaches it through
///   `ActionController::Current.controller` as Rails runs it. A pure
///   helper misjudged that way only takes the dynamic path; an impure
///   one cloned onto the class leaks or raises.
///
/// Calls make this a fixpoint: `current_account` that calls
/// `current_slug` that reads `params[:slug]` is impure, and so is a
/// method that calls `current_account`. Only this controller's own
/// methods are resolved: ingest asks first on one controller file at a
/// time, and again, like the lowering, on the controller its concerns
/// were spliced into.
fn class_side_safe_methods(controller: &Controller) -> crate::det::HashMap<Symbol, Vec<Symbol>> {
    use crate::expr::LValue;

    const KERNEL_FUNCTIONS: &[&str] = &[
        "Array", "Float", "Hash", "Integer", "Rational", "String", "format", "sprintf",
        "lambda", "proc", "loop", "raise", "fail", "puts", "print", "p", "pp", "rand",
        "block_given?",
    ];

    fn touches_instance(
        e: &Expr,
        own: &crate::det::HashSet<Symbol>,
        calls: &mut Vec<Symbol>,
    ) -> bool {
        match &*e.node {
            ExprNode::Ivar { .. } | ExprNode::SelfRef | ExprNode::Super { .. } => return true,
            ExprNode::MethodRef { recv: None, .. } => return true,
            ExprNode::Assign { target: LValue::Ivar { .. }, .. }
            | ExprNode::OpAssign { target: LValue::Ivar { .. }, .. } => return true,
            ExprNode::MultiAssign { targets, .. }
                if targets.iter().any(|t| matches!(t, LValue::Ivar { .. })) =>
            {
                return true;
            }
            ExprNode::Defined { operand } => return touches_instance(operand, own, calls),
            ExprNode::Send { recv, method, args, block, .. }
                if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) =>
            {
                if own.contains(method) {
                    if !calls.contains(method) {
                        calls.push(method.clone());
                    }
                } else if !KERNEL_FUNCTIONS.contains(&method.as_str()) {
                    return true;
                }
                return args.iter().any(|a| touches_instance(a, own, calls))
                    || block.as_ref().is_some_and(|b| touches_instance(b, own, calls));
            }
            _ => {}
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| {
            if !found && touches_instance(c, own, calls) {
                found = true;
            }
        });
        found
    }

    // A name also defined class-side (`def self.label` beside
    // `def label`) is not resolved: a clone's bare `label` would reach
    // that class method, not the instance method the original called.
    let class_side: crate::det::HashSet<&Symbol> =
        controller.class_methods().map(|m| &m.name).collect();
    let own: crate::det::HashSet<Symbol> = controller
        .actions()
        .map(|a| a.name.clone())
        .filter(|name| !class_side.contains(name))
        .collect();

    let mut calls_of: crate::det::HashMap<Symbol, Vec<Symbol>> = crate::det::HashMap::default();
    let mut unsafe_names: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    for a in controller.actions() {
        let calls = calls_of.entry(a.name.clone()).or_default();
        let touches = !own.contains(&a.name)
            || touches_instance(&a.body, &own, calls)
            || a.opt_params.iter().any(|(_, d)| touches_instance(d, &own, calls))
            || a.kw_params
                .iter()
                .any(|(_, d)| d.as_ref().is_some_and(|d| touches_instance(d, &own, calls)));
        if touches {
            unsafe_names.insert(a.name.clone());
        }
    }
    loop {
        let newly: Vec<Symbol> = calls_of
            .iter()
            .filter(|(name, calls)| {
                !unsafe_names.contains(*name) && calls.iter().any(|c| unsafe_names.contains(c))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if newly.is_empty() {
            break;
        }
        unsafe_names.extend(newly);
    }
    calls_of.retain(|name, _| !unsafe_names.contains(name));
    calls_of
}

/// Does `f` apply to the action named `action_name`?
fn filter_applies(f: &Filter, action_name: &Symbol) -> bool {
    if f.only_present || !f.only.is_empty() {
        f.only.contains(action_name)
    } else if !f.except.is_empty() {
        !f.except.contains(action_name)
    } else {
        true
    }
}

/// Does `f` carry an `if:`/`unless:` guard (Symbol- or lambda-form)?
/// A guarded filter is runtime-conditional on something the splice site
/// can't evaluate, so it can't be spliced into an action body wholesale
/// — see the comment on `inline_before_filters`.
fn filter_is_guarded(f: &Filter) -> bool {
    f.if_cond.is_some()
        || f.unless_cond.is_some()
        || f.if_cond_expr.is_some()
        || f.unless_cond_expr.is_some()
}

/// The condition under which a guarded skip skips: its `if:` or the
/// negation of its `unless:`, in either spelling, since Rails appends each
/// to the opposite option of the callback. `None` for an unguarded skip.
fn skip_condition(skip: &Filter) -> Option<Expr> {
    let syn = |node: ExprNode| Expr::new(crate::span::Span::synthetic(), node);
    let predicate = |name: &Symbol| syn(ExprNode::Send { recv: None, method: name.clone(), args: vec![], block: None, parenthesized: false });
    let not = |e: Expr| syn(ExprNode::Send { recv: Some(e), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false });
    let parts: Vec<Expr> = [
        skip.if_cond.as_ref().map(predicate),
        skip.if_cond_expr.clone(),
        skip.unless_cond.as_ref().map(|c| not(predicate(c))),
        skip.unless_cond_expr.clone().map(not),
    ]
    .into_iter()
    .flatten()
    .collect();
    parts.into_iter().reduce(or_expr)
}

fn or_expr(left: Expr, right: Expr) -> Expr {
    Expr::new(
        crate::span::Span::synthetic(),
        ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: crate::expr::BoolOpSurface::Symbol, left, right },
    )
}

/// The targets this controller's own `skip_before_action` calls name.
fn own_skipped_before_targets(controller: &Controller) -> crate::det::HashSet<Symbol> {
    controller
        .filters()
        .filter(|f| f.kind.skipped_kind() == Some(FilterKind::Before))
        .map(|f| f.target.clone())
        .collect()
}

/// May `f`'s target body be spliced into the actions it applies to?
/// Not when the filter is guarded (`filter_is_guarded`), and not when
/// its target method leaves early with `return`: spliced into an action,
/// that `return` would leave the ACTION, while in Rails it ends only the
/// filter method and the chain goes on unless the filter rendered or
/// redirected. `def require_login; return if logged_in?; redirect_to
/// login_path; end` then answered a signed-in request with an empty 200
/// instead of running the action. Such a filter stays a call in the
/// preamble, where its `return` ends the call and `return if
/// performed?` decides the halt, as Rails does.
///
/// Nor a `prepend_before_action`: Rails runs it ahead of every filter
/// registered before it, which the preamble's hoist does and splicing
/// in declaration order does not.
///
/// Nor a filter whose method calls `super`: in the action it would be the
/// action's own.
///
/// Nor a filter the controller's own `skip_before_action` names
/// (`own_skipped_before_targets`): the preamble applies the skip's
/// `only:`/`except:`/`if:` (`narrow`), and a splice would run the
/// filter regardless (#2687).
fn filter_is_spliceable(f: &Filter, privs: &[Action], own_skipped: &crate::det::HashSet<Symbol>) -> bool {
    !f.prepend
        && !filter_is_guarded(f)
        && !own_skipped.contains(&f.target)
        && !privs
            .iter()
            .find(|a| a.name == f.target)
            .is_some_and(|a| crate::lower::model_to_library::contains_return(&a.body) || calls_super(&a.body))
}

/// May this controller's own filters be inlined into its action bodies
/// at all?
///
/// Inlining moves a filter INTO the action, and the preamble runs
/// BEFORE the action — so an inlined filter always runs after every
/// preamble one, whatever the source said. That is fine while all of a
/// controller's own inlinable filters are declared before its
/// non-inlinable ones, and wrong the moment they are not.
///
/// campfire's RoomsController is the counter-example that made this a
/// bug rather than a theory:
///
/// ```ruby
/// before_action :set_room,                  only: %i[ show destroy ]
/// before_action :ensure_can_administer,     only: %i[ destroy ]
/// before_action :remember_last_room_visited, only: :show
/// ```
///
/// The first two target this controller's own private methods and were
/// inlined; the third's target lives on ApplicationController (a
/// concern included there), so it stayed in the preamble and ran FIRST
/// — reading `@room` before `set_room` had set it, and dying on nil.
///
/// The judgment is per-CONTROLLER, not per-action: the preamble is one
/// statement list shared by every action, so "inline for `show` but not
/// for `destroy`" would need the preamble's `only:`/`except:` scoping
/// rewritten per filter. Declining wholesale costs the ivar typing that
/// inlining seeds (`@room` reads as untyped again) and nothing else —
/// the preamble emits the same calls in declaration order, with the
/// halt checks it already builds.
///
/// ANCESTORS' filters are not consulted: Rails runs them before the
/// controller's own, which is exactly where the preamble puts them.
fn own_filter_inlining_is_ordered(controller: &Controller, privs: &[Action]) -> bool {
    let own_priv = |target: &Symbol| privs.iter().any(|a| &a.name == target);
    let own_skipped = own_skipped_before_targets(controller);
    let consts = crate::ingest::controller::ScopeConsts::for_controller(controller);
    let mut seen_inlinable = false;
    for item in &controller.body {
        match item {
            ControllerBodyItem::Filter { filter: f, .. }
                if matches!(f.kind, FilterKind::Before | FilterKind::Around) =>
            {
                // An around runs the action inside its block, and what is inlined
                // in the action with it: a filter declared before the around would
                // run inside it.
                //
                // A guarded or early-returning own-private filter is never
                // inlined (see `filter_is_spliceable`): it stays in the
                // preamble exactly like an ancestor-target filter, so it doesn't
                // count as "inlinable" for this ordering check either.
                if matches!(f.kind, FilterKind::Before)
                    && own_priv(&f.target)
                    && filter_is_spliceable(f, privs, &own_skipped)
                {
                    seen_inlinable = true;
                } else if seen_inlinable {
                    return false;
                }
            }
            ControllerBodyItem::Unknown { expr, .. } => {
                // Lambda/block `before_action` and `around_action` stay in the
                // preamble; inlining an earlier own-private filter into the
                // action body would execute it AFTER the lambda/block filter.
                let is_preamble_filter = crate::ingest::controller::lambda_filter_target_with_consts(
                    expr,
                    Some(&controller.name),
                    &consts,
                )
                .is_some_and(|t| !t.is_after())
                    || crate::ingest::controller::is_around_block_filter(expr);
                if is_preamble_filter && seen_inlinable {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// The names `body` calls on the controller itself: receiverless sends
/// and sends on `self`, the dynamic sends of a literal name
/// (`send(:name)`, `public_send`, `__send__`), and the bound methods it
/// takes the same way (`method(:name)`, `&method(:name)`). One of those
/// whose name is not a literal sets `dynamic`.
fn collect_self_send_names(
    body: &Expr,
    out: &mut crate::det::HashSet<Symbol>,
    dynamic: &mut bool,
) {
    let on_self = |recv: &Option<Expr>| {
        recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    };
    match &*body.node {
        ExprNode::Send { recv, method, args, .. } if on_self(recv) => {
            out.insert(method.clone());
            let named = match (method.as_str(), args.as_slice()) {
                ("method", [arg]) => Some(arg),
                ("send" | "public_send" | "__send__", [arg, ..]) => Some(arg),
                _ => None,
            };
            match named.map(|arg| &*arg.node) {
                Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => {
                    out.insert(value.clone());
                }
                Some(ExprNode::Lit { value: crate::expr::Literal::Str { value } }) => {
                    out.insert(Symbol::from(value.as_str()));
                }
                Some(_) => *dynamic = true,
                None => {}
            }
        }
        ExprNode::MethodRef { recv, name } if on_self(recv) => {
            out.insert(name.clone());
        }
        _ => {}
    }
    body.node.for_each_child(&mut |c| collect_self_send_names(c, out, dynamic));
}

/// Return a copy of `action` with every applicable before_action
/// filter target's body prepended to the action body. A filter
/// applies when its `only:` includes the action name, or its
/// `except:` doesn't, or it has neither (unconditional).
///
/// A guarded filter (`if:`/`unless:`) is skipped here regardless —
/// splicing its target's body straight into the action body would run
/// it unconditionally, which is a correctness bug, not just a missed
/// optimization: `before_action :reject_paging, if: :paging?` answered
/// 401 for every request, paged or not, and the harmful direction is
/// just as real (`if: :public?` on a cache-header filter would mark
/// every response publicly cacheable). A guarded filter is left for
/// `build_filter_preamble`, which already turns `if:`/`unless:` into a
/// runtime condition (`cond_from_guards`) around the dispatch call.
/// A filter whose target leaves early with `return` is left there too
/// (`filter_is_spliceable`): spliced in, its `return` would leave the
/// action.
///
/// A prepended body that can render/redirect/head is followed by
/// `return if performed?`, exactly as the preamble does for the filters
/// it owns. Rails halts the chain on a filter that responds, and an
/// inlined one had been losing that: campfire's `ensure_can_administer`
/// emitted `head(:forbidden)` and then `@room.destroy` ran anyway, so a
/// non-administrator got a 403 AND the room was deleted.
fn inline_before_filters(
    action: &Action,
    filters: &[&Filter],
    privs: &[Action],
    own_skipped: &crate::det::HashSet<Symbol>,
    resolve: &dyn Fn(&Symbol, &mut dyn FnMut(&Expr)),
) -> Action {
    let action_name = &action.name;
    let mut prepended: Vec<Expr> = Vec::new();
    for f in filters {
        if !filter_applies(f, action_name) || !filter_is_spliceable(f, privs, own_skipped) {
            continue;
        }
        // Look up the filter's target action by name in privs.
        // (Filter targets are conventionally private actions; if the
        // target isn't found, skip — could be a built-in framework
        // helper we don't model.)
        let Some(target) = privs.iter().find(|a| &a.name == &f.target) else {
            continue;
        };
        match &*target.body.node {
            ExprNode::Seq { exprs } => prepended.extend(exprs.iter().cloned()),
            _ => prepended.push(target.body.clone()),
        }
        // Same resolver-following check the preamble uses, so a filter
        // that delegates its redirect still halts.
        if can_halt_within(&target.body, resolve, &mut std::collections::BTreeSet::new()) {
            prepended.push(halt_if_performed());
        }
    }
    if prepended.is_empty() {
        return action.clone();
    }
    // Compose: prepended filter stmts + action body stmts → new Seq.
    let mut combined: Vec<Expr> = prepended;
    match &*action.body.node {
        ExprNode::Seq { exprs } => combined.extend(exprs.iter().cloned()),
        _ => combined.push(action.body.clone()),
    }
    let mut new_action = action.clone();
    // The combined Seq wraps this action's statements (plus prepended
    // filter statements that carry their own spans) — it attributes to
    // the action body it was derived from.
    new_action.body = Expr::new(
        action.body.span,
        ExprNode::Seq { exprs: combined },
    );
    new_action
}

/// Whether an own before filter that may respond would be spliced into the
/// actions of a controller with an after filter. The splice halts by
/// returning from the action, which the dispatcher cannot tell from an
/// action that ran, so it would run the after filters Rails skips once the
/// chain is halted.
fn spliced_halt_meets_an_after_filter(
    controller: &Controller,
    all_controllers: &[Controller],
    privs: &[Action],
) -> bool {
    let has_after = |c: &Controller| {
        let consts = crate::ingest::controller::ScopeConsts::for_controller(c);
        c.body.iter().any(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => matches!(filter.kind, FilterKind::After),
            ControllerBodyItem::Unknown { expr, .. } => {
                crate::ingest::controller::lambda_filter_target_with_consts(expr, Some(&c.name), &consts)
                    .is_some_and(|t| t.is_after())
            }
            _ => false,
        })
    };
    let own_skipped = own_skipped_before_targets(controller);
    let ancestors = ancestor_chain(controller, all_controllers);
    // The refusal is often a method of the parent's, or one whose `super` is.
    let resolve = |name: &Symbol, visit: &mut dyn FnMut(&Expr)| {
        for c in std::iter::once(controller).chain(ancestors.iter().rev().copied()) {
            let Some(a) = c.actions().find(|a| &a.name == name) else { continue };
            visit(&a.body);
            if !calls_super(&a.body) {
                break;
            }
        }
    };
    let may_halt = |f: &Filter| {
        matches!(f.kind, FilterKind::Before)
            && filter_is_spliceable(f, privs, &own_skipped)
            && privs
                .iter()
                .find(|a| a.name == f.target)
                .is_some_and(|a| can_halt_within(&a.body, &resolve, &mut std::collections::BTreeSet::new()))
    };
    controller.filters().any(may_halt) && (has_after(controller) || ancestors.iter().copied().any(has_after))
}

/// Assemble the before_action preamble for `controller`'s dispatcher —
/// the filters `inline_before_filters` can't reach. Order matches Rails:
/// ancestors' filters first (root-most ancestor first), then the
/// controller's own, each set in declaration order. Covered here:
///
///   - inherited filters (declared on an ancestor — ApplicationController's
///     `before_action :authenticate_user` firing for subclass actions);
///   - own filters whose target method is defined on an ancestor
///     (`before_action :require_logged_in_user, only: [...]` where the
///     method lives on ApplicationController);
///   - own block-form filters (`before_action { @page = page }`), read
///     from the Unknown body item the ingester round-trips them as.
///
/// Own filters whose targets are this controller's private methods are
/// excluded — those are inlined into the action bodies upstream (the
/// body-typer seeds ivar types from them), so a controller with only
/// those (the blog shape) gets an empty preamble and a byte-identical
/// dispatcher. `skip_before_action` targets anywhere in the chain drop
/// the matching filter. A filter naming a method that resolves nowhere
/// in the chain (a framework built-in) is dropped, matching the
/// previous silently-skipped behavior — except
/// `verify_authenticity_token`, the forgery check, which the ruby
/// family's runtime defines (Rails' `default_protect_from_forgery`,
/// which would also put it at the head of every chain, is gated off
/// below).
fn build_filter_preamble(
    controller: &Controller,
    all_controllers: &[Controller],
    own_privs: &[Action],
    own_privs_inlined: bool,
) -> Vec<PreambleStmt> {
    let chain = ancestor_chain(controller, all_controllers);

    // Skips, kept whole rather than reduced to a set of names: a skip
    // carries `only:`/`except:` of its own, and campfire's
    // `allow_unauthenticated_access only: %i[new create]` means the
    // filter still runs everywhere else. Dropping the filter outright
    // would sign every other action out of its own authentication —
    // `destroy` (sign OUT) among them.
    //
    // Each filter and skip also keeps its place in the chain's
    // registrations (ancestors first, each body in order): a skip removes
    // only what was registered before it, so `before_action :x`,
    // `skip_before_action :x`, `before_action :x` still runs `x` (#2687).
    // Places count from 1, so a filter not found there (the default
    // forgery check, place 0) comes before every skip.
    let registered: Vec<&Filter> = chain.iter().copied().chain(std::iter::once(controller)).flat_map(|c| c.filters()).collect();
    let place = |f: &Filter| registered.iter().position(|r| std::ptr::eq(*r, f)).map_or(0, |at| at + 1);
    let skips: Vec<(usize, &Filter)> = registered.iter().enumerate().filter(|(_, f)| f.kind.is_skip()).map(|(at, f)| (at + 1, *f)).collect();

    // Resolve a filter target's body — self first, then nearest ancestor
    // (Ruby method resolution order) — so the halting check can be
    // scoped to filters that can actually render/redirect.
    let find_target = |name: &Symbol| -> Option<&Action> {
        let mut scopes: Vec<&Controller> = vec![controller];
        scopes.extend(chain.iter().rev().copied());
        for c in scopes {
            if let Some(a) = c.actions().find(|a| &a.name == name) {
                return Some(a);
            }
        }
        None
    };

    let mut preamble: Vec<PreambleStmt> = Vec::new();
    // Apply every skip naming this target. An unscoped skip removes the
    // filter; a scoped one narrows where it still runs, which the
    // dispatcher already enforces per action (`filter_cond` emits the
    // only/except guard).
    let narrow = |f: &Filter| -> Option<Filter> {
        // `only: []` matches no action in Rails (`ActionFilter` over an
        // empty list), so the filter never runs.
        if f.only_present && f.only.is_empty() {
            return None;
        }
        let at = place(f);
        let mut f = f.clone();
        for skip in skips
            .iter()
            .filter(|(skip_at, _)| *skip_at > at)
            .map(|(_, s)| *s)
            .filter(|s| s.target == f.target && s.kind.skipped_kind().as_ref() == Some(&f.kind))
            // A skip with `only: []` skips no action.
            .filter(|s| !(s.only_present && s.only.is_empty()))
        {
            // A skip with `if:`/`unless:` skips the filter only while its
            // condition holds, so the filter runs unless that condition
            // does, or-ed with the conditions of any other guarded skip
            // and the filter's own `unless:` (#2687). Read for an
            // unscoped skip; a guarded skip with `only:`/`except:` is read
            // as main reads it, as if it had no guard.
            if skip.only.is_empty() && skip.except.is_empty() && !skip.unread_guard {
                if let Some(cond) = skip_condition(skip) {
                    f.unless_cond_expr = Some(match f.unless_cond_expr.take() {
                        Some(earlier) => or_expr(earlier, cond),
                        None => cond,
                    });
                    continue;
                }
            }
            if skip.only.is_empty() && skip.except.is_empty() {
                return None;
            }
            // A filter that names its actions loses the skipped ones
            // from that list: the guard reads `only:` alone when it has
            // one, so an `except:` beside it would not be checked.
            if !f.only.is_empty() && !skip.only.is_empty() {
                f.only.retain(|a| !skip.only.contains(a));
                if f.only.is_empty() {
                    return None;
                }
            }
            for a in &skip.only {
                if f.only.is_empty() && !f.except.contains(a) {
                    f.except.push(a.clone());
                }
            }
            // `skip … except: [:x]` skips everywhere BUT x, so what
            // survives runs only for x.
            if !skip.except.is_empty() {
                f.only = if f.only.is_empty() {
                    skip.except.clone()
                } else {
                    f.only.iter().filter(|a| skip.except.contains(a)).cloned().collect()
                };
                if f.only.is_empty() {
                    return None;
                }
            }
        }
        Some(f)
    };
    let forgery_strategy = forgery_strategy(controller, &chain);
    let push_call = |f: &Filter, preamble: &mut Vec<PreambleStmt>| {
        let Some(f) = narrow(f) else { return };
        let f = &f;
        let Some(target) = find_target(&f.target) else {
            // The one framework-defined target the chain carries: the
            // ruby family's `Base#verify_authenticity_token`, which
            // answers 422 on a forged request — so the chain halts
            // after it.
            if f.target.as_str() == VERIFY_AUTHENTICITY_TOKEN {
                let handler = match forgery_strategy {
                    "null_session" => Some("verify_authenticity_token_or_null_session"),
                    "reset_session" => Some("verify_authenticity_token_or_reset_session"),
                    _ => None,
                };
                let filter = match handler {
                    Some(name) => Filter { target: Symbol::from(name), ..f.clone() },
                    None => f.clone(),
                };
                // (a halt check on every handler: the strict targets' null session still answers 422)
                preamble.push(PreambleStmt::Call { filter, halt_check: true });
            }
            return;
        };
        preamble.push(PreambleStmt::Call {
            filter: f.clone(),
            // Follows receiverless calls into the controller's methods,
            // so a filter that delegates its redirect (campfire's
            // `require_authentication`) still halts the chain, and so
            // does one whose `super` answers.
            halt_check: method_can_halt(controller, &chain, &target.name),
        });
    };

    // Rails' default: `load_defaults` 5.2+ sets
    // `default_protect_from_forgery`, and ActionController::Base then
    // runs `protect_from_forgery with: :exception` on ITSELF — so the
    // filter heads every chain rooted there, before anything the app
    // declares. An app that writes the macro re-registers the same
    // callback, which ActiveSupport moves to the new position (campfire
    // declares it after `require_authentication`, so its `unless:
    // bot_key?` sees who signed in); the default then yields to it.
    // ActionController::API does not include the module.
    //
    // ON, matching Rails `load_defaults` 5.2+ (`default_protect_from_forgery`
    // → `protect_from_forgery with: :exception` on ActionController::Base).
    // `verify_authenticity_token` lives on the shared Base. An
    // ActionController::API parent is still skipped. Emitted tests keep
    // `allow_forgery_protection = false`, as Rails' test.rb does.
    // `:null_session` / `:reset_session` swap the handler in `push_call`.
    const IMPLICIT_DEFAULT: bool = true;
    let root_parent = chain.first().copied().unwrap_or(controller).parent.as_ref();
    let redeclared = chain.iter().copied().chain(std::iter::once(controller)).any(|c| {
        c.filters().any(|f| {
            matches!(f.kind, FilterKind::Before) && f.target.as_str() == VERIFY_AUTHENTICITY_TOKEN
        })
    });
    if IMPLICIT_DEFAULT
        && root_parent.is_some_and(|p| p.0.as_str() == "ActionController::Base")
        && !redeclared
    {
        push_call(&default_forgery_protection(), &mut preamble);
    }

    // Ancestors and the controller itself walk the same way, in body
    // order, so a block-form filter on a parent — one written there, or
    // a concern's `before_action do … end` the splice carried in —
    // lands in the preamble at its registered position. Walking only
    // `anc.filters()` here dropped every ancestor block: campfire's
    // `Current.request = request` never ran in any emitted controller.
    let own_priv_targets: crate::det::HashSet<&Symbol> =
        own_privs.iter().map(|a| &a.name).collect();
    let own_skipped = own_skipped_before_targets(controller);
    // `prepend_before_action` filters, collected separately and hoisted
    // to the front of the WHOLE chain at the end — Rails registers each
    // one at the head, ahead of every inherited filter too, so the
    // ordinary in-body-order walk below is the wrong place to place
    // them. Multiple prepends within one walk end up front-to-back in
    // REVERSE declaration order: each `prepend_before_action` Rails
    // sees unshifts onto the same head, so the last one declared is the
    // first one that runs. A `prepend_around_action` joins them as an
    // around `Call` at its place in that head: the dispatcher runs
    // everything after it inside its block.
    let mut prepends: Vec<PreambleStmt> = Vec::new();
    let bodies = chain.iter().map(|c| (*c, false)).chain(std::iter::once((controller, true)));
    for (c, is_own) in bodies {
        let mut scope_consts = crate::ingest::controller::ScopeConsts::for_controller(c);
        for item in &c.body {
            if let ControllerBodyItem::Unknown { expr, .. } = item {
                crate::ingest::controller::record_expr_scope_const(expr, Some(&c.name), &mut scope_consts);
            }
            match item {
                ControllerBodyItem::Filter { filter, .. }
                    if matches!(filter.kind, FilterKind::Before) =>
                {
                    if is_own
                        && own_privs_inlined
                        && own_priv_targets.contains(&filter.target)
                        && filter_is_spliceable(filter, own_privs, &own_skipped)
                    {
                        continue; // inlined into action bodies upstream
                    }
                    // Rails re-registers the one forgery callback where it is declared again, so an earlier one goes.
                    if filter.target.as_str() == VERIFY_AUTHENTICITY_TOKEN {
                        let is_forgery = |p: &PreambleStmt| {
                            matches!(p, PreambleStmt::Call { filter, .. }
                                if FORGERY_HANDLERS.contains(&filter.target.as_str()))
                        };
                        preamble.retain(|p| !is_forgery(p));
                        prepends.retain(|p| !is_forgery(p));
                    }
                    push_call(filter, if filter.prepend { &mut prepends } else { &mut preamble });
                }
                // `around_action` / `after_action` — at their place among
                // the others, since that is what an around runs inside its
                // block: a parent's `around_action :scoped` stands around
                // the record its children's `before_action` looks up. They
                // used to be dropped: lobsters' story page never loaded its
                // read ribbon, and `clear_session_cookie` never ran on any
                // page.
                ControllerBodyItem::Filter { filter, .. }
                    if matches!(filter.kind, FilterKind::Around | FilterKind::After) =>
                {
                    // Registering an around again, a parent's in a
                    // child, moves it: Rails' callback chain removes the
                    // earlier one of the same name before it appends or
                    // prepends the new one, whatever the new one's
                    // scope, so this comes before the narrowing drops an
                    // `only: []` registration.
                    if matches!(filter.kind, FilterKind::Around) {
                        let target = &filter.target;
                        let is_same = |p: &PreambleStmt| {
                            matches!(p, PreambleStmt::Call { filter, .. }
                                if matches!(filter.kind, FilterKind::Around) && &filter.target == target)
                        };
                        preamble.retain(|p| !is_same(p));
                        prepends.retain(|p| !is_same(p));
                    }
                    let Some(f) = narrow(filter) else { continue };
                    if find_target(&f.target).is_none() {
                        continue;
                    }
                    let at = if f.prepend { &mut prepends } else { &mut preamble };
                    at.push(PreambleStmt::Call { filter: f, halt_check: false });
                }
                // A lambda/proc/block-target `before_action` /
                // `after_action` / `prepend_before_action` — no Symbol
                // target, so it stayed `Unknown` through ingest (see
                // `ingest::controller::lambda_filter_target`, which
                // recognizes both the block-attached and the
                // argument-lambda surface).
                ControllerBodyItem::Unknown { expr, .. } => {
                    let Some(target) =
                        crate::ingest::controller::lambda_filter_target_with_consts(expr, Some(&c.name), &scope_consts)
                    else {
                        continue;
                    };
                    if target.only_present && target.only.is_empty() {
                        continue;
                    }
                    let after = target.is_after();
                    let is_prepend = target.is_prepend();
                    // A block that answers through the controller's own
                    // method (`before_action { turn_away unless admin? }`)
                    // halts the chain as a named filter does.
                    let halt_check = can_halt_within(
                        &target.body,
                        &|name, visit| visit_method(controller, &chain, name, visit),
                        &mut std::collections::BTreeSet::new(),
                    );
                    let stmt = PreambleStmt::Block {
                        body: target.body,
                        after,
                        only: target.only,
                        except: target.except,
                        if_cond: target.if_cond,
                        unless_cond: target.unless_cond,
                        if_cond_expr: target.if_cond_expr,
                        unless_cond_expr: target.unless_cond_expr,
                        halt_check,
                    };
                    if is_prepend {
                        prepends.push(stmt);
                    } else {
                        preamble.push(stmt);
                    }
                }
                _ => {}
            }
        }
    }
    // Rails' `protect_from_forgery` (ActionController::Base's own, under `default_protect_from_forgery`) appends
    // `verify_same_origin_request` too. Registered on Base before anything the app declares, it is the last after
    // callback to run; it acts only on a GET the forgery check marked that answered JavaScript.
    if IMPLICIT_DEFAULT && root_parent.is_some_and(|p| p.0.as_str() == "ActionController::Base") {
        let mut check = default_forgery_protection();
        check.kind = FilterKind::After;
        check.target = Symbol::from("verify_same_origin_request");
        // A `skip_after_action :verify_same_origin_request` the app writes narrows it as it does any after callback.
        if let Some(check) = narrow(&check) {
            preamble.insert(0, PreambleStmt::Call { filter: check, halt_check: false });
        }
    }
    // Hoist every `prepend_before_action` and `prepend_around_action` to
    // the head of the chain, in reverse declaration order — see the comment where `prepends` is
    // declared above.
    if !prepends.is_empty() {
        prepends.reverse();
        prepends.append(&mut preamble);
        preamble = prepends;
    }
    preamble
}

/// The forgery check's handlers, one per `protect_from_forgery with:` strategy.
const FORGERY_HANDLERS: [&str; 3] = [
    VERIFY_AUTHENTICITY_TOKEN,
    "verify_authenticity_token_or_null_session",
    "verify_authenticity_token_or_reset_session",
];

/// The filter ActionController::Base registers on itself under Rails'
/// `default_protect_from_forgery` — see `build_filter_preamble`.
fn default_forgery_protection() -> Filter {
    Filter {
        kind: FilterKind::Before,
        target: Symbol::from(VERIFY_AUTHENTICITY_TOKEN),
        target_span: crate::span::Span::synthetic(),
        from_concern: None,
        only: Vec::new(),
        except: Vec::new(),
        only_style: Default::default(),
        except_style: Default::default(),
        if_cond: None,
        unless_cond: None,
        if_cond_expr: None,
        unless_cond_expr: None,
        unread_guard: false,
        unread_options: false,
        only_present: false,
        block: None,
        prepend: false,
        forgery_strategy: None,
    }
}

/// Method names ending in `_path` / `_url` that this controller or one
/// of its ancestors DEFINES — the names `rewrite_route_helpers` must not
/// treat as route helpers. Rails injects route helpers by module
/// inclusion, so a `def` anywhere in the ancestry wins over them; the
/// suffix heuristic alone does not know that. campfire's
/// `post_authenticating_url` (a private method on the Authentication
/// concern, spliced into ApplicationController) and `logo_path` are the
/// corpus members that made this visible.
///
/// Always includes `controller_path`: ActionController::Base answers it
/// (and the lowerer synthesizes a literal override) even when no source
/// `def` appears in the ancestry.
pub(crate) fn route_helper_shadows(
    controller: &Controller,
    all: &[Controller],
) -> crate::det::HashSet<Symbol> {
    let mut out: crate::det::HashSet<Symbol> = ancestor_chain(controller, all)
        .into_iter()
        .chain(std::iter::once(controller))
        .flat_map(|c| c.body.iter())
        .filter_map(|item| match item {
            ControllerBodyItem::Action { action, .. } => Some(&action.name),
            _ => None,
        })
        .filter(|n| n.as_str().ends_with("_path") || n.as_str().ends_with("_url"))
        .cloned()
        .collect();
    out.insert(Symbol::from("controller_path"));
    out
}

/// Walk `parent` links root-first (`[ApplicationController]` for a
/// typical leaf controller). A parent that isn't among the ingested
/// controllers (ActionController::Base) ends the walk; the depth cap
/// guards against parent cycles.
/// `render formats: :svg` → `render :<action>, format: :svg`.
///
/// Rails' `formats:` names a format with no template: "render THIS
/// request's template in that format". The internal shape every
/// downstream pass already understands is a symbol template plus the
/// singular `format:` marker, which `rewrite_render_to_views` binds to
/// `Views::…show_svg` and `mime_for_format` tags with the right MIME. So
/// this only has to supply the template NAME.
///
/// Which name is the whole difficulty. campfire writes it inside a
/// PRIVATE helper — `render_initials`, called from `show` — so the
/// enclosing method's own name is not the template. The rule is the
/// UNIQUE CALLER: if exactly one of the controller's public actions
/// calls this helper, that action's template is the one Rails would
/// have rendered. Zero callers or several and it declines, because then
/// the answer genuinely depends on the request and guessing it would
/// bind a template the app never asked for.
///
/// A PUBLIC action writing `render formats:` is its own template, which
/// falls out of the same rule with no special case.
fn formats_only_render_template(
    controller: &Controller,
    method_name: &Symbol,
    is_public: bool,
) -> Option<Symbol> {
    if is_public {
        return Some(method_name.clone());
    }
    let mut callers = controller
        .actions()
        .filter(|a| &a.name != method_name && body_calls_method(&a.body, method_name));
    let first = callers.next()?;
    if callers.next().is_some() {
        return None;
    }
    Some(first.name.clone())
}

/// The routed action's name under a controller's own `action_name` (`lower::params_permit`).
fn reads_ivar(body: &Expr, name: &Symbol) -> bool {
    let mut found = matches!(&*body.node, ExprNode::Ivar { name: n } if n == name);
    body.node.for_each_child(&mut |c| found = found || reads_ivar(c, name));
    found
}

/// Does this body call `name` with no receiver (or on `self`)?
fn body_calls_method(body: &Expr, name: &Symbol) -> bool {
    let hit = matches!(
        &*body.node,
        ExprNode::Send { recv, method, .. }
            if method == name
                && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    );
    if hit {
        return true;
    }
    let mut found = false;
    body.node.for_each_child(&mut |c| {
        if !found && body_calls_method(c, name) {
            found = true;
        }
    });
    found
}

/// Rewrite a receiverless OPTIONS-ONLY render — `formats:`, `layout:`
/// and/or a resolvable `content_type:`, nothing else — to
/// `render(:<template>, <options>)`.
///
/// All three options say "this action's own template, rendered this
/// way": `formats: :svg` in another format (respelled as the internal
/// singular `format:` marker), `layout: false` without the layout
/// (kept as is — the Ruby emit's layout pass honors and strips it, as
/// it does for a partial), `content_type: "text/css"` / `content_type:
/// :css` the same as `formats:` when the value names (or reverse-maps
/// to, via `format_for_mime`) a format with a template — Mastodon's
/// `custom_css#show` writes `render content_type: :css` with no
/// template name at all. campfire's autocompletion endpoint answers
/// its Lexxy mention prompt with `format.html { render layout: false
/// }` since the Lexxy merge; left alone, that `render` reached
/// `Base#render(body, …)` with no body and raised on every HTML
/// request — the same shape an unresolved `content_type:`-only render
/// raised on every request to `custom_css#show`.
fn resolve_formats_only_render(e: &mut Expr, template: &Symbol) {
    e.node.for_each_child_mut(&mut |c| resolve_formats_only_render(c, template));
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &mut *e.node else {
        return;
    };
    if method.as_str() != "render" || args.len() != 1 {
        return;
    }
    let ExprNode::Hash { entries, kwargs: true } = &*args[0].node else { return };
    if entries.is_empty() {
        return;
    }
    let span = e.span;
    let sym = |s: &str| Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(s) } });
    let mut options: Vec<(Expr, Expr)> = Vec::new();
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return };
        match key.as_str() {
            "formats" => {
                let ExprNode::Lit { value: Literal::Sym { value: fmt } } = &*v.node else { return };
                options.push((sym("format"), sym(fmt.as_str())));
            }
            "layout" => options.push((k.clone(), v.clone())),
            // `content_type: :css` names the format directly, the same
            // as `formats:` above (and real Rails accepts a Mime::Type
            // symbol there, which is what Mastodon's source writes).
            // `content_type: "text/css"` is a MIME string instead —
            // resolved through the same reverse table
            // `mime_for_format`'s own arm feeds, so the two can't
            // disagree about what a format's canonical MIME is. A
            // value this can't resolve (a charset-qualified string, an
            // interpolated expression, an unlisted MIME) declines —
            // the render stays as written and keeps failing loudly,
            // rather than a guess silently mislabeling the response.
            "content_type" => {
                let fmt = match &*v.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
                    ExprNode::Lit { value: Literal::Str { value } } => {
                        match crate::lower::controller::body::format_for_mime(value) {
                            Some(f) => Symbol::from(f),
                            None => return,
                        }
                    }
                    _ => return,
                };
                options.push((sym("format"), sym(fmt.as_str())));
            }
            _ => return,
        }
    }
    let template_arg = Expr::new(
        span,
        ExprNode::Lit { value: Literal::Sym { value: template.clone() } },
    );
    let options = Expr::new(span, ExprNode::Hash { entries: options, kwargs: true });
    *args = vec![template_arg, options];
}

/// The ancestors' `<x>_params` helpers `controller` reaches and does not
/// declare a permit list for itself, nearest ancestor first: the
/// inherited half of the helper set its call sites are rewritten with.
pub(super) fn inherited_params_helpers(
    controller: &Controller,
    all: &[Controller],
    strict_dynamic_expect: bool,
) -> Vec<Action> {
    let settled: crate::det::HashSet<Symbol> = controller
        .actions()
        .filter(|a| self::params::first_permit_in_with(&a.body, strict_dynamic_expect).is_some())
        .map(|a| a.name.clone())
        .collect();
    let mut seen: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    let mut out = Vec::new();
    for c in ancestor_chain(controller, all).iter().rev() {
        for a in c.actions() {
            if a.name.as_str().ends_with("_params") && !settled.contains(&a.name) && seen.insert(a.name.clone()) {
                out.push(a.clone());
            }
        }
    }
    out
}

pub(crate) fn inherited_definitions<'a>(controller: &Controller, all: &'a [Controller]) -> Vec<&'a Action> {
    let mut seen: crate::det::HashSet<Symbol> = controller.actions().map(|a| a.name.clone()).collect();
    // Not in source order: Ruby keeps the later of two `def`s of one name.
    ancestor_chain(controller, all)
        .into_iter()
        .rev()
        .flat_map(|c| c.actions().collect::<Vec<_>>().into_iter().rev())
        .filter(|a| seen.insert(a.name.clone()))
        .collect()
}

/// The params spec an OVERRIDING `<x>_params` helper should yield —
/// the one an ancestor's helper of the same name declares.
///
/// Only consulted when THIS controller's own body declares no permit
/// list for that helper: a subclass that writes a full
/// `require(:r).permit(...)` chain has its own spec and needs nothing
/// from its parent.
fn inherited_params_spec<'a>(
    controller: &Controller,
    all: &[Controller],
    helper: &Symbol,
    specs: &'a ParamsSpecs,
) -> Option<&'a ParamsSpec> {
    if helper_spec_map(controller.actions(), specs).contains_key(helper) {
        return None;
    }
    for ancestor in ancestor_chain(controller, all).iter().rev() {
        if let Some(spec) = helper_spec_map(ancestor.actions(), specs).get(helper) {
            return Some(*spec);
        }
    }
    None
}

/// Actions of `controller` that a SUBCLASS overrides and reaches with
/// `super` — the ones whose implicit render must run in the DISPATCHER
/// rather than at the end of the action body.
///
/// Rails runs the default render AFTER the action returns
/// (`send_action` then `default_render` unless `performed?`), and we
/// inline it into the body instead. Those are the same thing until a
/// subclass writes
///
/// ```text
/// def create
///   super          # parent body runs...
///   head :created  # ...and THIS is the response
/// end
/// ```
///
/// where the inlined version fires the parent's default render while
/// `super` is still on the stack — before the subclass can respond at
/// all. campfire's `Messages::ByBotsController#create` is exactly that,
/// and every bot message died on `ActionView::MissingTemplate` for an
/// HTML request the subclass was about to answer with `head :created`.
///
/// DEMAND-GATED, and the demand is tiny: lobsters has no `super` in any
/// action, campfire has this one. A controller nobody subclasses this
/// way keeps a byte-identical body and dispatcher.
fn actions_reached_by_super(
    controller: &Controller,
    all: &[Controller],
) -> crate::det::HashSet<Symbol> {
    let mut out = crate::det::HashSet::default();
    let defines = |name: &Symbol| controller.actions().any(|a| &a.name == name);
    for sub in descendants(controller, all) {
        if sub.name == controller.name {
            continue;
        }
        for a in sub.actions() {
            if body_calls_super(&a.body) && defines(&a.name) {
                out.insert(a.name.clone());
            }
        }
    }
    out
}

/// Does this body reach `super` anywhere? Not just at top level — the
/// campfire case is a bare `super` as the first statement, but a
/// `super` inside a conditional reaches the parent body just the same,
/// and the question here is only "can the parent's body run as a
/// callee", which any occurrence answers.
fn body_calls_super(body: &Expr) -> bool {
    if matches!(&*body.node, ExprNode::Super { .. }) {
        return true;
    }
    let mut found = false;
    body.node.for_each_child(&mut |c| {
        if !found && body_calls_super(c) {
            found = true;
        }
    });
    found
}

/// The Views modules of every controller that inherits `controller`,
/// transitively — where a template the controller's own views lack may
/// still live (`rewrite_render_to_views`' subclass hook).
fn inheritor_view_modules(controller: &Controller, all: &[Controller]) -> Vec<String> {
    descendants(controller, all)
        .into_iter()
        .filter(|c| c.name != controller.name)
        .filter_map(views_module_name)
        .collect()
}

/// The view modules Rails' partial lookup falls back through: each
/// ancestor controller's view directory, nearest first
/// (`ApplicationController` is `Application`).
fn ancestor_view_modules(controller: &Controller, all: &[Controller]) -> Vec<String> {
    ancestor_chain(controller, all)
        .iter()
        .rev()
        .filter_map(|c| c.name.0.as_str().strip_suffix("Controller"))
        .filter(|stem| !stem.is_empty())
        .map(str::to_string)
        .collect()
}

/// Every method name a controller below this one defines (its own or a concern's): an inherited action
/// calling one of these by name runs that subclass's definition on the subclass's routes.
pub(super) fn has_subclasses(controller: &Controller, all: &[Controller]) -> bool {
    all.iter().any(|c| c.name == controller.name)
        && all.iter().any(|c| c.parent.as_ref() == Some(&controller.name))
}

pub(super) fn descendants<'a>(controller: &Controller, all: &'a [Controller]) -> Vec<&'a Controller> {
    if !has_subclasses(controller, all) {
        return Vec::new();
    }
    let mut first_by_name: crate::det::HashMap<&ClassId, *const Controller> = crate::det::HashMap::default();
    let mut by_parent: crate::det::HashMap<&ClassId, Vec<&'a Controller>> = crate::det::HashMap::default();
    for c in all {
        first_by_name.entry(&c.name).or_insert(c as *const Controller);
        if let Some(pid) = c.parent.as_ref() {
            by_parent.entry(pid).or_default().push(c);
        }
    }
    let mut seen_names: crate::det::HashSet<&ClassId> = crate::det::HashSet::default();
    let mut found: crate::det::HashSet<*const Controller> = crate::det::HashSet::default();
    let mut queue: Vec<&ClassId> = vec![&controller.name];
    seen_names.insert(&controller.name);
    while let Some(cur) = queue.pop() {
        if let Some(children) = by_parent.get(cur) {
            for &child in children {
                found.insert(child as *const Controller);
                if first_by_name.get(&child.name) == Some(&(child as *const Controller))
                    && seen_names.insert(&child.name)
                {
                    queue.push(&child.name);
                }
            }
        }
    }
    all.iter()
        .filter(|c| found.contains(&(*c as *const Controller)))
        .collect()
}

pub(super) fn descendant_method_names(controller: &Controller, all: &[Controller]) -> crate::det::HashSet<Symbol> {
    descendants(controller, all)
        .into_iter()
        .flat_map(|c| c.actions().map(|a| a.name.clone()))
        .collect()
}

/// Whether the controller has `route_param_recall::OVERLAY`, its own or inherited.
fn overlaid(controller: &Controller, all: &[Controller]) -> bool {
    let name = crate::lower::route_param_recall::OVERLAY;
    std::iter::once(controller)
        .chain(ancestor_chain(controller, all))
        .any(|c| c.actions().any(|a| a.name.as_str() == name))
}

pub(crate) fn ancestor_chain<'a>(controller: &Controller, all: &'a [Controller]) -> Vec<&'a Controller> {
    let mut chain: Vec<&'a Controller> = Vec::new();
    let mut cur = controller.parent.as_ref();
    while let Some(pid) = cur {
        // As long as the whole list: it goes round.
        if chain.len() >= all.len() {
            break;
        }
        let Some(p) = all.iter().find(|c| &c.name == pid) else { break };
        chain.push(p);
        cur = p.parent.as_ref();
    }
    chain.reverse();
    chain
}

/// Does this controller or an ancestor read `action_name`, bare or on
/// `self`? The scan covers actions, filter guards, and `dispatched`, the
/// bodies that the dispatcher runs (see `dispatcher_bodies`). Block and
/// lambda filters stay `Unknown` in the controller body, so only
/// `dispatched` has them. A concern's methods count too, because ingest
/// splices them into the controller.
fn reads_action_name(
    controller: &Controller,
    all: &[Controller],
    dispatched: &[&Expr],
    view_ivars: &ViewIvarMap,
    partials: &PartialMap,
) -> bool {
    let action_name = Symbol::from("action_name");
    let overridden = all.iter().any(|c| c.actions().any(|a| a.name == action_name));
    let reads = |e: &Expr| body_calls_method(e, &action_name) || (overridden && reads_ivar(e, &action_name));
    let mut chain = ancestor_chain(controller, all);
    chain.push(controller);
    // A method that renders a partial passes the request's `action_name` on to it, outside an action too (a helper, an inherited one).
    let renders_partial = |e: &Expr| body_renders_partial(e);
    // Named callback/rescue methods are lowered separately, possibly on
    // an ancestor. Their template binding can introduce the same reader
    // as an inline callback. Inspect that binding from source too.
    let contextual_views = view_ivars.values().any(|view| view.uses_action_name);
    let own_module = views_module_name(controller);
    let renders_with_action_name = |c: &Controller, e: &Expr| {
        contextual_views && {
            // This is only a query. Actual body lowering owns any
            // diagnostics; inspecting its binding must not report them.
            let c_mod = views_module_name(c);
            let (bound, _) = crate::emit::diagnostics::scope(|| rewrite_render_to_views(
                e, c_mod.as_deref(), &[], view_ivars, partials,
                "", false, false, &[], false, &ancestor_view_modules(c, all), &[]));
            if reads(&bound) {
                return true;
            }
            // Inherited actions rendering through a virtual subclass hook
            // resolve against this concrete controller's view module, where
            // the template may read `action_name` via `self.action_name()`.
            if c.name != controller.name && own_module.is_some() {
                let (sub_bound, _) = crate::emit::diagnostics::scope(|| rewrite_render_to_views(
                    e, own_module.as_deref(), &[], view_ivars, partials,
                    "", false, false, &[], false, &ancestor_view_modules(controller, all), &[]));
                return reads(&sub_bound);
            }
            false
        }
    };
    // A `layout` scoped by `only:`/`except:` can make a render outside the
    // actions pick its layout by `action_name` (`apply_layout_lowering`).
    let scoped_layout = chain
        .iter()
        .rev()
        .find_map(|c| match &c.layout {
            crate::dialect::LayoutDecl::Declared(call) => Some(call),
            crate::dialect::LayoutDecl::Inherit => None,
        })
        .is_some_and(|call| !call.only.is_empty() || !call.except.is_empty());
    dispatched.iter().any(|e| reads(e))
        || scoped_layout
        || LAYOUT_READS_ACTION_NAME.with(|c| c.get())
        || chain.iter().any(|c| {
            c.actions().any(|a| {
                reads(&a.body)
                    || a.opt_params.iter().any(|(_, d)| reads(d))
                    || a.kw_params.iter().filter_map(|(_, d)| d.as_ref()).any(reads)
                    || renders_partial(&a.body)
                    || renders_with_action_name(c, &a.body)
            })
                || c.filters().any(|f| {
                    [&f.block, &f.if_cond_expr, &f.unless_cond_expr]
                        .into_iter()
                        .flatten()
                        .any(reads)
                })
        })
}

#[cfg(test)]
mod action_name_probe_tests {
    use super::*;

    #[test]
    fn action_name_probe_does_not_report_serializer_diagnostics() {
        let tree = [
            ("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n"),
            ("config/routes.rb", "Rails.application.routes.draw do\n  get '/probes', to: 'probes#index'\nend\n"),
            ("app/controllers/probes_controller.rb", "class ProbesController < ActionController::Base\n  def index\n    render json: { value: 1 }, serializer: :custom\n  end\nend\n"),
        ].into_iter().map(|(path, source)| {
            (std::path::PathBuf::from(path), source.as_bytes().to_vec())
        }).collect();
        let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest probe");
        let controller = app.controllers.iter()
            .find(|c| c.name.0.as_str() == "ProbesController").expect("probe controller");
        let mut views = ViewIvarMap::default();
        views.insert(("Probes".into(), "context".into()),
            crate::lower::view_to_library::ViewArgs {
                uses_action_name: true,
                ..Default::default()
            });
        let partials = PartialMap::default();
        let (reads, inspection) = crate::emit::diagnostics::scope(|| {
            reads_action_name(controller, &app.controllers, &[], &views, &partials)
        });
        assert!(!reads);
        assert!(inspection.is_empty(), "inspection reported diagnostics: {inspection:?}");

        // Isolating inspection must not hide the real lowering refusal.
        let action = controller.actions().next().expect("index action");
        let (_, actual) = crate::emit::diagnostics::scope(|| {
            rewrite_render_to_views(&action.body, Some("Probes"), &[], &views,
                &partials, "index", true, false, &[], false, &[], &[])
        });
        assert_eq!(actual.len(), 1, "actual lowering diagnostics: {actual:?}");
        assert!(matches!(&actual[0].kind,
            crate::diagnostic::DiagnosticKind::LowerResidue { reason, .. }
                if reason.as_str() == "serializer_render_not_modelled"), "{:?}", actual[0]);
    }
}

fn body_renders_partial(e: &Expr) -> bool {
    if let ExprNode::Send { recv: None, method, args, .. } = &*e.node
        && matches!(method.as_str(), "render" | "render_to_string")
        && (args.iter().any(|a| matches!(&*a.node, ExprNode::Hash { entries, .. }
            if entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "partial"))))
            // `render "shared/_pager"`: the String form names the partial by its file.
            || args.first().is_some_and(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Str { value } }
                if value.rsplit('/').next().is_some_and(|leaf| leaf.starts_with('_')))))
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || body_renders_partial(c));
    found
}

/// Whether this body can render/redirect/head — DIRECTLY, or through a
/// method it calls that can.
///
/// The one-level answer is not enough for the shape Rails apps actually
/// write: campfire's `require_authentication` is
/// `restore_authentication || bot_authentication || request_authentication`,
/// and only that third method redirects. Reading one level deep said the
/// filter cannot respond, so the preamble emitted no `return if
/// performed?` after it and every later filter — and then the action —
/// ran on an unauthenticated request that had already been sent a
/// redirect.
///
/// `resolve` maps a receiverless call to the body it names, when the
/// controller (or an ancestor) defines it; `seen` stops a cycle. Only
/// receiverless sends are followed: a call on another object is that
/// object's business, and Rails' halting is about THIS controller's
/// filter chain. Super-chain definitions are visited in MRO order by
/// calling `visit` once per body, matching a concatenated `Seq`.
fn can_respond_within(
    body: &Expr,
    resolve: &dyn Fn(&Symbol, &mut dyn FnMut(&Expr)),
    seen: &mut std::collections::BTreeSet<Symbol>,
) -> bool {
    answers_within(body, false, resolve, seen)
}

/// Whether a filter with this body can halt the chain: it responds, or it
/// asks for a conditional GET, which is answered 304 when it is fresh. An
/// action that asks for one is not called responding above, since it
/// renders its template unless it was.
fn can_halt_within(
    body: &Expr,
    resolve: &dyn Fn(&Symbol, &mut dyn FnMut(&Expr)),
    seen: &mut std::collections::BTreeSet<Symbol>,
) -> bool {
    answers_within(body, true, resolve, seen)
}

fn answers_within(
    body: &Expr,
    conditional_get: bool,
    resolve: &dyn Fn(&Symbol, &mut dyn FnMut(&Expr)),
    seen: &mut std::collections::BTreeSet<Symbol>,
) -> bool {
    fn walk(
        e: &Expr,
        conditional_get: bool,
        found: &mut bool,
        resolve: &dyn Fn(&Symbol, &mut dyn FnMut(&Expr)),
        seen: &mut std::collections::BTreeSet<Symbol>,
    ) {
        if *found {
            return;
        }
        if crate::lower::controller::is_response_terminal(e) {
            *found = true;
            return;
        }
        if let ExprNode::Send { recv, method, .. } = &*e.node {
            if method.as_str() == "render_404"
                || crate::lower::controller::HTTP_AUTH_CHALLENGES.contains(&method.as_str())
            {
                *found = true;
                return;
            }
            let self_call = match recv {
                None => true,
                Some(r) => matches!(&*r.node, ExprNode::SelfRef),
            };
            if conditional_get && self_call && matches!(method.as_str(), "fresh_when" | "stale?") {
                *found = true;
                return;
            }
            if self_call && seen.insert(method.clone()) {
                resolve(method, &mut |callee| {
                    if !*found {
                        walk(callee, conditional_get, found, resolve, seen);
                    }
                });
                if *found {
                    return;
                }
            }
        }
        e.node.for_each_child(&mut |c| walk(c, conditional_get, found, resolve, seen));
    }
    let mut found = false;
    walk(body, conditional_get, &mut found, resolve, seen);
    found
}

/// Rails' `forgery_protection_strategy` is a class attribute: the last
/// `protect_from_forgery` up the chain sets it for the one callback, wherever
/// that callback sits; the implicit default is `:exception`.
pub(crate) fn forgery_strategy<'a>(controller: &'a Controller, ancestors: &[&'a Controller]) -> &'a str {
    ancestors
        .iter()
        .copied()
        .chain(std::iter::once(controller))
        .flat_map(|c| c.filters())
        .filter_map(|f| f.forgery_strategy.as_ref())
        .last()
        .map_or("exception", |s| s.as_str())
}

/// The body a receiverless call of `name` runs on this controller: its own
/// method's, or its nearest ancestor's (`ancestors` is root first, as
/// [`ancestor_chain`] gives them). One that calls `super` brings the next
/// one with it. Above them all the runtime has a `verify_authenticity_token`,
/// which answers 422 under most strategies: under the others it answers
/// nothing, and a check for an answer finds none.
fn visit_method(controller: &Controller, ancestors: &[&Controller], name: &Symbol, visit: &mut dyn FnMut(&Expr)) {
    for c in std::iter::once(controller).chain(ancestors.iter().rev().copied()) {
        let Some(m) = c.actions().find(|m| &m.name == name) else { continue };
        visit(&m.body);
        if !calls_super(&m.body) {
            return;
        }
    }
    if name.as_str() == VERIFY_AUTHENTICITY_TOKEN {
        let head = ExprNode::Send { recv: None, method: Symbol::from("head"), args: vec![], block: None, parenthesized: true };
        visit(&Expr::new(Span::synthetic(), head));
    }
}

/// Whether a filter named `name` can halt this controller's chain, in its
/// own body or in one its `super` reaches.
fn method_can_halt(controller: &Controller, ancestors: &[&Controller], name: &Symbol) -> bool {
    let mut seen = std::collections::BTreeSet::from([name.clone()]);
    let mut found = false;
    visit_method(controller, ancestors, name, &mut |body| {
        found = found || can_halt_within(body, &|callee, visit| visit_method(controller, ancestors, callee, visit), &mut seen);
    });
    found
}

/// Whether the action `super` reaches renders the template of the action's name and nothing else, where this controller
/// has one of its own: Rails looks it up from the controller that runs, and the parent's body names the parent's.
fn super_renders_this_template(action: &Action, controller: &Controller, all: &[Controller], view_ivars: &ViewIvarMap) -> bool {
    let name = action.name.as_str();
    if !views_module_name(controller).is_some_and(|m| view_ivars.contains_key(&(m, name.to_string()))) {
        return false;
    }
    fn walk(e: &Expr, name: &str, own: &mut bool, other: &mut bool) {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
            match method.as_str() {
                "render" => match args.first().map(|a| &*a.node) {
                    None => *own = true,
                    Some(ExprNode::Lit { value: Literal::Sym { value } }) if value.as_str() == name => *own = true,
                    Some(ExprNode::Lit { value: Literal::Str { value } }) if value == name => *own = true,
                    _ => *other = true,
                },
                "redirect_to" | "redirect_back" | "redirect_back_or_to" | "head" | "send_data" | "send_file" | "respond_to" | "respond_with" => *other = true,
                _ => {}
            }
        }
        e.node.for_each_child(&mut |c| walk(c, name, own, other));
    }
    let chain = ancestor_chain(controller, all);
    let Some(reached) = chain.iter().rev().find_map(|c| c.actions().find(|a| a.name == action.name)) else { return false };
    let (mut own, mut other) = (false, false);
    walk(&reached.body, name, &mut own, &mut other);
    own && !other
}

fn calls_super(body: &Expr) -> bool {
    let mut found = matches!(&*body.node, ExprNode::Super { .. });
    body.node.for_each_child(&mut |c| found = found || calls_super(c));
    found
}

/// ApplicationController baseline — methods every action body may
/// reference via implicit-self dispatch. Signatures are loose
/// (`Untyped` for kwargs, return Nil for terminal helpers); refining
/// per-arg types lands when a routing-table-aware typer surfaces.
fn insert_baseline_controller_methods(info: &mut crate::analyze::ClassInfo) {
    use crate::lower::typing::fn_sig;
    let any_hash = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };

    // Terminals — render/redirect/head/render_404 all return Nil.
    // The framework runtime declares these with named keyword params
    // (`render(html, status: 200)`, `redirect_to(path, notice: nil,
    // alert: nil, status: :found)`), so the trailing kwargs Hash
    // SHOULD stay as bare named-args at the call site. Use a
    // `KeywordRest` `**opts` shape so the body-typer's
    // normalize_trailing_kwargs treats the trailing Hash as kwargs
    // (kept), not as a positional Hash (flipped). The simplification
    // doesn't matter for typing — we don't check per-key types of
    // controller render options today.
    let kw_rest_opts = || -> Ty {
        Ty::Fn(Box::new(FnTy {
            params: vec![crate::ty::Param {
                name: Symbol::from("opts"),
                ty: any_hash.clone().into(),
                kind: crate::ty::ParamKind::KeywordRest,
            }].into(),
            block: None,
            ret: std::sync::Arc::new(Ty::Nil),
            effects: crate::effect::EffectSet::pure(),
        }))
    };
    let positional_with_kwargs = |first_name: &str, first_ty: Ty| -> Ty {
        Ty::Fn(Box::new(FnTy {
            params: vec![
                crate::ty::Param {
                    name: Symbol::from(first_name),
                    ty: first_ty.into(),
                    kind: crate::ty::ParamKind::Required,
                },
                crate::ty::Param {
                    name: Symbol::from("opts"),
                    ty: any_hash.clone().into(),
                    kind: crate::ty::ParamKind::KeywordRest,
                },
            ].into(),
            block: None,
            ret: std::sync::Arc::new(Ty::Nil),
            effects: crate::effect::EffectSet::pure(),
        }))
    };
    info.instance_methods
        .entry(Symbol::from("render"))
        .or_insert_with(|| positional_with_kwargs("html", Ty::Untyped));
    info.instance_methods
        .entry(Symbol::from("redirect_to"))
        .or_insert_with(|| positional_with_kwargs("location", Ty::Untyped));
    info.instance_methods
        .entry(Symbol::from("redirect_back"))
        .or_insert_with(kw_rest_opts);
    info.instance_methods
        .entry(Symbol::from("redirect_back_or_to"))
        .or_insert_with(|| positional_with_kwargs("fallback_location", Ty::Untyped));
    info.instance_methods
        .entry(Symbol::from("head"))
        .or_insert_with(|| fn_sig(vec![(Symbol::from("status"), Ty::Sym)], Ty::Nil));

    // `performed?` — the before_action preamble's halting check
    // (`return if performed?` after a filter that can render/redirect).
    info.instance_methods
        .entry(Symbol::from("performed?"))
        .or_insert_with(|| fn_sig(vec![], Ty::Bool));

    // Rails' response surface on the controller, which IS the response
    // in the shared runtime: `self.response_body = body` serves a page
    // rendered to a string (campfire's MessagesController and
    // CachedResponses), and `media_type` is the content type without
    // its parameters. `runtime/ruby/action_controller/base.rb` defines
    // all three; without these entries a strict target cannot resolve
    // the sends that reach them.
    let str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    info.instance_methods
        .entry(Symbol::from("response_body"))
        .or_insert_with(|| fn_sig(vec![], Ty::Str));
    info.instance_methods
        .entry(Symbol::from("response_body="))
        .or_insert_with(|| fn_sig(vec![(Symbol::from("value"), str_or_nil)], Ty::Str));
    info.instance_methods
        .entry(Symbol::from("media_type"))
        .or_insert_with(|| fn_sig(vec![], Ty::Str));
    // Re-typing a lowered controller needs the same writer surface as
    // source analysis. Its assignment value is still the RHS, not String.
    info.instance_methods
        .entry(Symbol::from("content_type="))
        .or_insert(Ty::Untyped);

    // Rails' implicit `protect_from_forgery` heads every chain; the
    // preamble emits a bare `verify_authenticity_token` send that must
    // resolve on Self (otherwise lowered_real_blog_typing_residual
    // trips on TyVar). Lives on the shared Base; return is Nil.
    info.instance_methods
        .entry(Symbol::from("verify_authenticity_token"))
        .or_insert_with(|| fn_sig(vec![], Ty::Nil));
    // The after callback the same macro appends (`verify_same_origin_request`), a bare send on Self too.
    info.instance_methods
        .entry(Symbol::from("verify_same_origin_request"))
        .or_insert_with(|| fn_sig(vec![], Ty::Nil));
    for handler in ["verify_authenticity_token_or_null_session", "verify_authenticity_token_or_reset_session"] {
        info.instance_methods.entry(Symbol::from(handler)).or_insert_with(|| fn_sig(vec![], Ty::Nil));
    }
    info.instance_methods
        .entry(Symbol::from("verified_request?"))
        .or_insert_with(|| fn_sig(vec![], Ty::Bool));

    // Implicit-`params` — actions read `@params` (the lowerer rewrote
    // bare `params` → `@params`) which the typer should treat as a
    // Hash-shaped object. The instance-method version is for cases
    // the rewrite missed.
    info.instance_methods
        .entry(Symbol::from("params"))
        .or_insert_with(|| fn_sig(vec![], any_hash));

    // `request_format` — accessor populated by main.rb from the path's
    // `.json` suffix sniff. Action bodies branch on `request_format ==
    // :json` after the Jbuilder-lowerer respond_to flatten; without a
    // signature here the body-typer leaves the bare call as TyVar.
    // Tagged AttributeReader so per-target emit (TS getter, Rust
    // field) treats it as a property read, not a method call.
    info.instance_methods
        .entry(Symbol::from("request_format"))
        .or_insert_with(|| fn_sig(vec![], Ty::Sym));
    info.instance_method_kinds
        .entry(Symbol::from("request_format"))
        .or_insert(AccessorKind::AttributeReader);

    info.instance_methods
        .entry(Symbol::from("assign_action_name"))
        .or_insert_with(|| fn_sig(vec![(Symbol::from("name"), Ty::Sym)], Ty::Str));
    info.instance_methods
        .entry(Symbol::from("action_name"))
        .or_insert_with(|| fn_sig(vec![], Ty::Str));
    info.instance_method_kinds
        .entry(Symbol::from("action_name"))
        .or_insert(AccessorKind::AttributeReader);
}

/// `rescue_from <Class>[, <Class>] { … }` / `rescue_from <Class>, with:
/// :handler` — the controller's exception handlers, ancestors first
/// then the controller's own declarations.
///
/// Rails registers them on `process_action`, so they cover the filter
/// chain as well as the action; and it walks the registry in REVERSE,
/// so a subclass's handler wins over the one it inherits. Order here is
/// declaration order (furthest ancestor through the subclass);
/// `synthesize_process_action` reverses it into Ruby's source-order
/// `rescue` matching.
///
/// The declaration arrives as an `Unknown` class-body item, which is
/// exactly where it has always been — dropped, silently, because
/// nothing asked. Two spellings, both from Rails' own docs: a BLOCK,
/// and `with:` naming a handler method. A block PARAMETER binds the
/// exception; a `with:` handler is called with it when the method takes
/// one, and bare when it does not — Rails allows both arities and the
/// method is on this controller or above it, so the arity is known here.
///
/// Anything else — a splat of classes, a String class name, a `with:`
/// whose value is not a Symbol — is left alone rather than guessed at:
/// a handler that swallows the wrong exception is worse than one that
/// never runs.
fn collect_rescue_handlers(
    controller: &Controller,
    all_controllers: &[Controller],
    format_breadth: FormatBreadth,
) -> Vec<RescueHandler> {
    let mut out: Vec<RescueHandler> = Vec::new();
    // ancestor_chain is already ordered from the furthest ancestor.
    // Inherited declarations precede subclass declarations; last wins.
    let mut chain = ancestor_chain(controller, all_controllers);
    chain.push(controller);
    // The method a `with:` names is called on this controller: its own, or
    // the nearest ancestor's, whichever class declares the handler. Rails
    // calls it bare where its arity is 0 and hands it the exception
    // otherwise, so an optional parameter, a rest or `(...)` takes it.
    let takes_exception = |name: &Symbol| {
        let arity = |c: &&Controller| -> Option<(usize, bool)> {
            if let Some(a) = own_method(c, name) {
                let optional = !a.opt_params.is_empty()
                    || a.rest_param.is_some()
                    || a.anonymous_formal == Some(crate::dialect::AnonymousFormal::Forwarding);
                return Some((a.params.fields.len(), optional));
            }
            // `attr_reader :handler` is a method of no parameters, and the
            // nearest class's reader is what Rails calls.
            collect_attr_accessor_methods(c).into_iter().find(|m| &m.name == name).map(|m| (m.params.len(), false))
        };
        chain.iter().rev().find_map(|c| arity(&c)).is_some_and(|(required, optional)| match required {
            0 => optional,
            // Two required parameters raise in Rails, which hands the handler
            // one exception; here the call stays bare, as on main.
            required => required == 1,
        })
    };
    for &c in &chain {
        // A declaration under a class-body `if`/`unless Rails.env.<env>?` is registered or not as the class loads; the
        // environment does not change after, so its handler re-raises where the condition says it was never declared.
        let mut guards: Vec<Expr> = Vec::new();
        let mut declarations: Vec<(&Expr, Option<(usize, bool)>)> = Vec::new();
        for item in &c.body {
            let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
            match &*expr.node {
                ExprNode::If { cond, then_branch, else_branch } if rails_env_guard(cond).is_some() => {
                    let guard = guards.len();
                    guards.push(rails_env_guard(cond).expect("checked"));
                    for (branch, holds) in [(then_branch, true), (else_branch, false)] {
                        let stmts: Vec<&Expr> = match &*branch.node {
                            ExprNode::Seq { exprs } => exprs.iter().collect(),
                            _ => vec![branch],
                        };
                        declarations.extend(stmts.into_iter().map(|e| (e, Some((guard, holds)))));
                    }
                }
                _ => declarations.push((expr, None)),
            }
        }
        for (expr, guard) in declarations {
            let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else {
                continue;
            };
            if method.as_str() != "rescue_from" || args.is_empty() {
                continue;
            }
            let span = expr.span;
            let exc = Symbol::from("__rescued");
            // Trailing `with:` hash, when present.
            let with: Option<Symbol> = match args.last().map(|a| &*a.node) {
                Some(ExprNode::Hash { entries, kwargs: true }) => {
                    let mut found = None;
                    for (k, v) in entries {
                        let key = match &*k.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                            _ => "",
                        };
                        if key != "with" {
                            found = None;
                            break;
                        }
                        match &*v.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => {
                                found = Some(value.clone())
                            }
                            _ => {
                                found = None;
                                break;
                            }
                        }
                    }
                    match found {
                        Some(sym) => Some(sym),
                        None => continue,
                    }
                }
                _ => None,
            };
            let class_args = if with.is_some() { &args[..args.len() - 1] } else { &args[..] };
            if class_args.is_empty()
                || !class_args.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. }))
            {
                continue;
            }
            let body = match (&with, block) {
                (Some(name), _) => {
                    let args = if takes_exception(name) {
                        vec![Expr::new(
                            span,
                            ExprNode::Var { id: crate::ident::VarId(0), name: exc.clone() },
                        )]
                    } else {
                        Vec::new()
                    };
                    Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(Expr::new(span, ExprNode::SelfRef)),
                            method: name.clone(),
                            args,
                            block: None,
                            parenthesized: true,
                        },
                    )
                }
                (None, Some(b)) => match &*b.node {
                    ExprNode::Lambda { params, extra_params, body, .. } if extra_params.is_empty() => {
                        // A block parameter names the exception; rewrite
                        // the reads to the rescue binding rather than
                        // renaming the binding, which would collide with
                        // a sibling handler's own parameter name.
                        match params.first() {
                            Some(p) => rename_local(body, p, &exc),
                            None => body.clone(),
                        }
                    }
                    _ => continue,
                },
                (None, None) => continue,
            };
            // A handler body answers the request the way an action does,
            // so its `respond_to` flattens the same way — left whole it
            // reached spinel as a bare `respond_to` in every controller
            // (upstream lobsters: 41 refusals from three handlers).
            let body = unwrap_respond_to_with_format_dispatch(&body, format_breadth);
            let active = guard.map(|(i, holds)| (&guards[i], holds)).map(|(cond, holds)| if holds {
                cond.clone()
            } else {
                Expr::new(span, ExprNode::Send { recv: Some(cond.clone()), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false })
            });
            out.push(RescueHandler { classes: class_args.to_vec(), body, active });
        }
    }
    out
}

/// `Rails.env.<name>?`, the one class-body condition whose answer is fixed for the life of the process, as the
/// condition the runtime can answer: a predicate `Rails::Env` does not define (`review?`) as `Rails.env == "review"`,
/// which is what Rails' inquirer answers for it.
fn rails_env_guard(cond: &Expr) -> Option<Expr> {
    let (inner, negated) = match &*cond.node {
        ExprNode::Send { recv: Some(inner), method, args, .. } if method.as_str() == "!" && args.is_empty() => (inner, true),
        _ => (cond, false),
    };
    let ExprNode::Send { recv: Some(env), method, args, block: None, .. } = &*inner.node else { return None };
    let name = method.as_str().strip_suffix('?')?;
    let on_env = matches!(&*env.node, ExprNode::Send { recv: Some(rails), method: m, args, .. }
        if m.as_str() == "env" && args.is_empty()
            && matches!(&*rails.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Rails"));
    if !on_env || !args.is_empty() || name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return None;
    }
    if matches!(name, "development" | "production" | "test" | "staging" | "local") {
        return Some(cond.clone());
    }
    let span = inner.span;
    let equal = Expr::new(span, ExprNode::Send {
        recv: Some(env.clone()),
        method: Symbol::from("=="),
        args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Str { value: name.to_string() } })],
        block: None,
        parenthesized: false,
    });
    Some(if negated {
        Expr::new(cond.span, ExprNode::Send { recv: Some(equal), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false })
    } else {
        equal
    })
}

/// `framework`, plus each ivar the analyzer typed where `body` reads it (the union of its reads, unresolved ones left
/// out); the framework's own entries stand.
/// A private helper's declared answer is gradual (`Untyped`); the analyzer typed its body. Where that is a record or
/// nil (`@current_company ||= …`), the retyping takes it, so a call's association reads resolve to their owner.
// Not the emitted signature: a strict target's helper keeps the gradual answer it is declared with.
fn analyzed_record_return(controller: &Controller, name: &Symbol, sig: &Ty) -> Ty {
    let Ty::Fn(f) = sig else { return sig.clone() };
    if !matches!(*f.ret, Ty::Untyped) {
        return sig.clone();
    }
    let Some(action) = controller.actions().find(|a| &a.name == name) else { return sig.clone() };
    // Not with an early `return`: the body's type is only its last value's, which leaves the returned ones out.
    if has_return(&action.body) {
        return sig.clone();
    }
    let Some(body_ty) = action.body.ty.clone() else { return sig.clone() };
    let record = |t: &Ty| matches!(t, Ty::Class { .. });
    let ok = match &body_ty {
        Ty::Class { .. } => true,
        Ty::Union { variants } => variants.iter().any(record) && variants.iter().all(|v| record(v) || matches!(v, Ty::Nil)),
        _ => false,
    };
    if !ok {
        return sig.clone();
    }
    let mut f = f.clone();
    f.ret = std::sync::Arc::new(body_ty);
    Ty::Fn(f)
}

fn has_return(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Return { .. } => return true,
        ExprNode::Lambda { .. } => return false,
        // Not skipped with the other lambdas: a `return` in a call's own block leaves the method.
        ExprNode::Send { block: Some(b), method, .. } if !matches!(method.as_str(), "lambda" | "define_method") => {
            if matches!(&*b.node, ExprNode::Lambda { body, .. } if has_return(body)) {
                return true;
            }
        }
        ExprNode::Apply { block: Some(b), .. } | ExprNode::Super { block: Some(b), .. } if matches!(&*b.node, ExprNode::Lambda { body, .. } if has_return(body)) => return true,
        _ => {}
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || has_return(c));
    found
}

fn with_analyzed_ivar_reads(
    framework: &crate::det::HashMap<Symbol, Ty>,
    body: &Expr,
) -> crate::det::HashMap<Symbol, Ty> {
    fn walk(e: &Expr, out: &mut crate::det::HashMap<Symbol, Ty>) {
        if let ExprNode::Ivar { name } = &*e.node
            && let Some(ty) = e.ty.as_ref().filter(|t| !t.is_open() && !t.is_unknown())
        {
            let joined = match out.remove(name) {
                Some(prev) => crate::analyze::union_of(prev, ty.clone()),
                None => ty.clone(),
            };
            out.insert(name.clone(), joined);
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut reads = crate::det::HashMap::default();
    walk(body, &mut reads);
    let mut out = framework.clone();
    for (name, ty) in reads {
        out.entry(name).or_insert(ty);
    }
    out
}

/// Each ivar `body` hands a template and does not write itself, typed as the template's own parameter where `ivars`
/// has nothing for it: `def show; end` behind a `before_action :set_article` that stays a call reads `@article`
/// nowhere but in the synthesized `Views::Articles.show(@article)`.
fn seed_ivars_only_a_template_reads(
    body: &Expr,
    classes: &crate::det::HashMap<ClassId, crate::analyze::ClassInfo>,
    ivars: &mut crate::det::HashMap<Symbol, Ty>,
) {
    fn walk<'a>(
        e: &'a Expr,
        classes: &'a crate::det::HashMap<ClassId, crate::analyze::ClassInfo>,
        passed: &mut Vec<(&'a Symbol, &'a Ty)>,
        written: &mut crate::det::HashSet<&'a Symbol>,
    ) {
        let mut writes = |target: &'a crate::expr::LValue| {
            if let crate::expr::LValue::Ivar { name } = target {
                written.insert(name);
            }
        };
        match &*e.node {
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => writes(target),
            ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(writes),
            ExprNode::Send { recv: Some(recv), method, args, .. } => {
                if let ExprNode::Const { path } = &*recv.node
                    && path.first().is_some_and(|root| root.as_str() == "Views")
                    && let Some(view) = classes.get(&ClassId(Symbol::from(path.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("::"))))
                    && let Some(Ty::Fn(sig)) = view.class_methods.get(method)
                {
                    for (arg, param) in args.iter().zip(sig.params.iter()) {
                        if let ExprNode::Ivar { name } = &*arg.node
                            && !param.ty.is_open()
                            && !param.ty.is_unknown()
                        {
                            passed.push((name, &param.ty));
                        }
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, classes, passed, written));
    }
    let (mut passed, mut written) = (Vec::new(), crate::det::HashSet::default());
    walk(body, classes, &mut passed, &mut written);
    for (name, ty) in passed {
        if !written.contains(name) {
            ivars.entry(name.clone()).or_insert_with(|| ty.clone());
        }
    }
}

/// `from` → `to` for every bare local read in `body`.
fn rename_local(body: &Expr, from: &Symbol, to: &Symbol) -> Expr {
    fn walk(e: &Expr, from: &Symbol, to: &Symbol) -> Expr {
        if let ExprNode::Var { id, name } = &*e.node {
            if name == from {
                return Expr::new(e.span, ExprNode::Var { id: *id, name: to.clone() });
            }
        }
        let mut out = e.clone();
        out.node.for_each_child_mut(&mut |c| *c = walk(c, from, to));
        out
    }
    walk(body, from, to)
}

/// Walk the controller body in source order, partitioning actions at
/// the `private` marker. Filters and unknown class-body statements are
/// dropped here — filters get re-synthesized into `process_action`,
/// unknowns (e.g. `allow_browser`) carry no semantics in spinel.
fn split_public_private_actions(c: &Controller) -> (Vec<&Action>, Vec<&Action>) {
    let mut pubs = Vec::new();
    let mut privs = Vec::new();
    let mut seen_private = false;
    for item in &c.body {
        match item {
            ControllerBodyItem::PrivateMarker { .. } => seen_private = true,
            ControllerBodyItem::Action { action, .. } => {
                if seen_private {
                    privs.push(action);
                } else {
                    pubs.push(action);
                }
            }
            _ => {}
        }
    }
    (pubs, privs)
}

/// Convert one `Action` into a `MethodDef`. Renames `new` →
/// `new_action` (Ruby `def new` would shadow `Object#new`); applies
/// the full action-body rewrite pipeline (see `lower_action_body`).
/// `is_public` gates the implicit-render synthesis: private filter
/// targets (`set_article`) and param helpers (`article_params`)
/// don't render — their callers do.
fn action_to_method(
    a: &Action,
    controller: &Controller,
    all_controllers_for_params: &[Controller],
    privs: &[Action],
    // `privs` plus every inherited `*_params` helper — the MRO-correct
    // list the params-helper rewrites resolve against.
    params_privs: &[Action],
    json_helpers: &std::collections::BTreeMap<Symbol, ClassId>,
    is_public: bool,
    params_specs: &ParamsSpecs,
    assocs: &crate::lower::scope_chain::AssocRegistry,
    json_actions: &crate::det::HashSet<Symbol>,
    text_format_actions: &TextFormatActions,
    view_ivars: &ViewIvarMap,
    partials: &PartialMap,
    format_breadth: FormatBreadth,
    shadows: &crate::det::HashSet<Symbol>,
    route_id_segments: &crate::det::HashMap<String, Vec<bool>>,
    inferred_params: Option<&crate::det::HashMap<(ClassId, Symbol), Vec<Ty>>>,
    deferred_renders: &crate::det::HashSet<Symbol>,
    deferred_out: &mut crate::det::HashMap<Symbol, Expr>,
    responders_with_behavior: &respond_with::Responders,
) -> MethodDef {
    let method_name = method_name_for_action(a.name.as_str());
    // Required positionals, optionals (so `def get_from_cache(opts = {})`
    // round-trips instead of emitting `def get_from_cache` and crashing
    // the body that reads `opts`), `*rest`, the keywords, `**rest`, and
    // the anonymous `**` / `...` — `Action::formal_params`. The call sites
    // in this very controller pass all of them, so a `def` without one
    // raises `ArgumentError` the first time its action runs.
    //
    // Keywords are carried, not converted: ruby has keyword arguments,
    // and turning them into positionals would lose the two things that
    // make them keywords — any order, and skipping an optional one. A
    // target that cannot express a kind says so instead (see the emit).
    let params: Vec<Param> = a.formal_params();
    // Order matters: turbo_stream is tested before json, so an action
    // with both templates picks the one the request actually asked for.
    let mut variants: Vec<&str> = Vec::new();
    let text_formats = text_format_actions.get(&a.name).map(Vec::as_slice).unwrap_or(&[]);
    if text_formats.contains(&"turbo_stream") {
        variants.push("turbo_stream");
    }
    if json_actions.contains(&a.name) {
        variants.push("json");
    }
    if text_formats.contains(&"js") {
        variants.push("js");
    }
    if text_formats.contains(&"md") {
        variants.push("md");
    }
    if text_formats.contains(&"atom") {
        variants.push("atom");
    }
    // An overriding `<x>_params` yields its parent's params class —
    // see `lower_overriding_params_helper`.
    let formats_template =
        formats_only_render_template(controller, &a.name, is_public);
    let inherited_spec = if a.name.as_str().ends_with("_params") {
        inherited_params_spec(controller, all_controllers_for_params, &a.name, params_specs)
    } else {
        None
    };
    // A responding helper may be inherited, and may delegate:
    // `Api::BaseController` defines `sign_in_and_render` and a subclass
    // action's whole body is a call to it, or to a helper that calls
    // it. Each receiverless call resolves to its nearest definition —
    // the controller's own, then its ancestors' — and is followed. A
    // definition that calls `super` brings the next one with it.
    let (can_respond_via_helper, may_be_fresh) = {
        let chain = ancestor_chain(controller, all_controllers_for_params);
        let resolve = |name: &Symbol, visit: &mut dyn FnMut(&Expr)| visit_method(controller, &chain, name, visit);
        (
            can_respond_within(&a.body, &resolve, &mut std::collections::BTreeSet::new()),
            can_halt_within(&a.body, &resolve, &mut std::collections::BTreeSet::new()),
        )
    };
    let inheritor_modules = inheritor_view_modules(controller, all_controllers_for_params);
    let ancestor_modules = ancestor_view_modules(controller, all_controllers_for_params);
    let chain: Vec<&Controller> = std::iter::once(controller).chain(ancestor_chain(controller, all_controllers_for_params).into_iter().rev()).collect();
    let responder_expr = chain.iter().find_map(|c| {
        c.body.iter().find_map(|item| {
            let crate::dialect::ControllerBodyItem::Unknown { expr, .. } = item else { return None };
            match &*expr.node {
                ExprNode::Assign { target: crate::expr::LValue::Attr { recv, name }, value } if matches!(&*recv.node, ExprNode::SelfRef) && name.as_str() == "responder" => Some(value),
                // The setter call a class body writes as `self.responder = v`.
                ExprNode::Send { recv: Some(recv), method, args, .. } if method.as_str() == "responder=" && matches!(&*recv.node, ExprNode::SelfRef) && args.len() == 1 => args.first(),
                _ => None,
            }
        })
    });
    // Past `ancestor_chain`'s depth a further ancestor may declare other formats.
    let chain_complete = !chain.last().and_then(|c| c.parent.as_ref()).is_some_and(|p| all_controllers_for_params.iter().any(|c| &c.name == p));
    let responder_keeps_defaults = !responder_expr.is_some_and(|r| respond_with::names_responder_with_behavior(r, &responders_with_behavior.with_behavior));
    let html_only = respond_with::html_only_declared(&chain) == Some(true);
    let json_only = respond_with::json_only_declared(&chain) == Some(true);
    // Native renders an action's template from the controller's own view directory. A json-only action whose
    // template could come from an ancestor's directory instead keeps its call: Rails would render that template.
    let json_template_inherited = json_only
        && !json_actions.contains(&a.name)
        && chain.iter().skip(1).any(|c| views_module_name(c).is_some_and(|m| view_ivars.contains_key(&(m, format!("{}_json", a.name.as_str())))));
    let respond_with_body = (chain_complete && responder_keeps_defaults && (html_only || json_only) && !json_template_inherited).then(|| {
        let has_template = if json_only {
            json_actions.contains(&a.name)
        } else {
            chain.iter().any(|c| views_module_name(c).is_some_and(|m| view_ivars.contains_key(&(m, a.name.as_str().to_string()))))
        };
        // The chain's root: an app controller's parent the app does not define.
        let on_api = chain.last().and_then(|c| c.parent.as_ref()).is_some_and(|p| p.0.as_str().trim_start_matches("::") == "ActionController::API");
        let view_rendering = !on_api || responders_with_behavior.jbuilder_loaded;
        respond_with::lower(
            &a.body,
            &respond_with::Facts { action: is_public.then_some(a.name.as_str()), has_template, responder: responder_expr, json: json_only, view_rendering },
        )
    });
    let (body, deferred_tail) = lower_action_body(
        respond_with_body.as_ref().unwrap_or(&a.body),
        controller,
        a.name.as_str(),
        privs,
        params_privs,
        json_helpers,
        is_public,
        params_specs,
        assocs,
        &variants,
        view_ivars,
        partials,
        format_breadth,
        shadows,
        route_id_segments,
        deferred_renders.contains(&a.name),
        // The parent's action may have rendered (`def create; super; end` over an engine's controller).
        can_respond_via_helper
            || (calls_super(&a.body) && !super_renders_this_template(a, controller, all_controllers_for_params, view_ivars)),
        may_be_fresh,
        inherited_spec,
        formats_template.as_ref(),
        &inheritor_modules,
        /*preserve_named_layout=*/ false,
        overlaid(controller, all_controllers_for_params),
        &descendant_method_names(controller, all_controllers_for_params),
        &ancestor_modules, &action_formals(a));
    if let Some(tail) = deferred_tail {
        deferred_out.insert(a.name.clone(), tail);
    }
    // Action params type to Untyped for now — Rails action signatures
    // are conventionally `def show(id)` with all-string CGI inputs;
    // refinement to per-route param types can ride on a later
    // routing-table-aware pass.
    //
    // Return type:
    //   - Public actions terminate in render/redirect (synthesized or
    //     explicit) → Nil.
    //   - Private `_params` helpers return the typed `<Resource>Params`
    //     class (callers do `Model.from_params(comment_params)`). The
    //     class comes from the permit list in the helper's OWN BODY, not
    //     from stripping `_params` off its name: campfire's `bot_params`
    //     permits `:user`, and one resource can carry several lists.
    //   - Other private actions default to Nil; refine when a
    //     forcing fixture surfaces.
    // Routing redirects override `same_host_location` so an author-written
    // external location is allowed. The only caller is the inherited runtime
    // `redirect_to`, which app call-site inference never sees, so the
    // parameter would stay `Untyped`. Kotlin, C#, and Swift then emit
    // `Any?` / `object?` against Base's `(String) -> String` and the
    // override does not compile. The contract is the same String the
    // runtime signature declares.
    let host_policy = controller.name.0.as_str() == crate::ingest::routes::REDIRECT_CONTROLLER
        && a.name.as_str() == "same_host_location";
    let ret_ty = if host_policy {
        Ty::Str
    } else if a.name.as_str() == crate::lower::route_param_recall::OVERLAY {
        // The request's path parameters, which its views take: the same Hash the runtime's `path_parameters` is.
        Ty::Hash { key: Ty::Str.into(), value: Ty::Str.into() }
    } else if !is_public && method_name.ends_with("_params") {
        let spec = self::params::first_permit_in_with(&a.body, params_specs.strict_dynamic_expect)
            .and_then(|(resource, fields, nested)| params_specs.find(&resource, &fields, &nested));
        if let Some(spec) = spec {
            Ty::Class { id: spec.class_id.clone(), args: vec![].into() }
        } else if crate::lower::params_permit::filtered_permit_helpers(std::slice::from_ref(a)).contains(&a.name) {
            self::params::params_hash_ty()
        } else if let Some(ty) = crate::lower::params_permit::permitted_helper_ty(a) {
            ty
        } else {
            // No recognized permit list: the `_params` suffix is a naming
            // convention, not a contract. A guard filter named
            // `check_kind_params` can answer `nil` or a `head(...)` result,
            // not a Hash — pinning Hash[Symbol, untyped] here is the same
            // mistake the blanket-Nil pin above was (issue #810). Untyped
            // lets the compiler infer from the body instead; campfire's
            // `role_params`, which builds a bare Hash, still infers Hash.
            Ty::Untyped
        }
    } else if is_public {
        // Routed actions terminate in render/redirect → Nil.
        Ty::Nil
    } else if let Some(ty) = crate::lower::params_permit::permitted_helper_ty(a) {
        ty
    } else {
        // Helper/private methods RETURN VALUES — lobsters'
        // get_from_cache yields the (stories, show_more) pair its
        // actions destructure, user_token_link builds a URL. The old
        // blanket Nil was a WRONG PIN the AOT trusted: spinel refused
        // `@a, @b = get_from_cache(...)` as a nil destructure (and the
        // massign repro matrix showed every honest shape passes).
        // Untyped lets the compiler infer from the body instead.
        Ty::Untyped
    };
    // Private-helper params take the analyzer's call-site-unified type
    // when one landed (campfire's `broadcast_create_room(room)` has one
    // caller, and it passes a `Room`); `Var` entries and rest slots
    // stay `Untyped` — a slot no call site informed is still gradual.
    // Positional alignment matches `unify_params_from_call_sites`
    // (required positionals first, then optionals — the same order
    // `params` was just built in).
    // Keyed by the SOURCE name (`a.name`) — the analyzer typed the app
    // before `method_name_for_action`'s renames (`new` → `new_action`).
    let unified = inferred_params
        .and_then(|t| t.get(&(controller.name.clone(), a.name.clone())));
    let sig_params: Vec<(Symbol, Ty)> = params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let ty = if p.rest {
                Ty::Untyped
            } else if host_policy {
                Ty::Str
            } else {
                unified
                    .and_then(|v| v.get(i))
                    .filter(|t| !matches!(t, Ty::Var { .. }))
                    .cloned()
                    .unwrap_or(Ty::Untyped)
            };
            // A defaulted param also holds its DEFAULT whenever a caller
            // leaves it out, and the call-site unification only sees the
            // callers that pass it. lobsters' `render_created_comment(
            // comment, show_tree_lines = true)` had one caller passing a
            // params String, so the slot said `String?` and the two
            // one-argument callers handed spinel `true` for a C string.
            let ty = match &p.default {
                Some(d) if !p.rest && !matches!(ty, Ty::Untyped) => {
                    match default_literal_ty(d) {
                        Some(dt) => union_with(ty, dt),
                        None => Ty::Untyped,
                    }
                }
                _ => ty,
            };
            (p.name.clone(), ty)
        })
        .collect();
    let signature = mark_param_kinds(crate::lower::typing::fn_sig(sig_params, ret_ty), &params);
    // All actions (public + private) are Method — bodies are
    // imperative and computed. AttributeReader is reserved for
    // pure ivar-backed reads that can lower to a TS field.
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(method_name),
        receiver: MethodReceiver::Instance,
        params,
        body,
        signature: Some(signature),
        effects: a.effects.clone(),
        enclosing_class: Some(controller.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: a.block_param.clone().map(Param::positional),
    }
}

/// Synthesize Rails' `ActionController::ImplicitRender#default_render` on a
/// controller whose bodies call `default_render` directly (e.g.
/// `RequestTiming.span(:render) { default_render }`). Dispatches on
/// `action_name` to each public action's lowered implicit render tail.
#[allow(clippy::too_many_arguments)]
fn synthesize_default_render_method(
    publics: &[Action],
    controller: &Controller,
    all_controllers: &[Controller],
    privs: &[Action],
    params_privs: &[Action],
    json_helpers: &std::collections::BTreeMap<Symbol, ClassId>,
    params_specs: &ParamsSpecs,
    assocs: &crate::lower::scope_chain::AssocRegistry,
    json_actions: &crate::det::HashSet<Symbol>,
    text_format_actions: &TextFormatActions,
    view_ivars: &ViewIvarMap,
    partials: &PartialMap,
    format_breadth: FormatBreadth,
    shadows: &crate::det::HashSet<Symbol>,
    route_id_segments: &crate::det::HashMap<String, Vec<bool>>,
) -> MethodDef {
    let inheritor_modules = inheritor_view_modules(controller, all_controllers);
    let ancestor_modules = ancestor_view_modules(controller, all_controllers);
    let overridden_below = descendant_method_names(controller, all_controllers);
    let is_overlaid = overlaid(controller, all_controllers);
    let nil_body = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
    let mut arms: Vec<crate::expr::Arm> = Vec::new();
    for a in publics {
        let mut variants: Vec<&str> = Vec::new();
        let text_formats = text_format_actions.get(&a.name).map(Vec::as_slice).unwrap_or(&[]);
        if text_formats.contains(&"turbo_stream") {
            variants.push("turbo_stream");
        }
        if json_actions.contains(&a.name) {
            variants.push("json");
        }
        if text_formats.contains(&"js") {
            variants.push("js");
        }
        if text_formats.contains(&"md") {
            variants.push("md");
        }
        if text_formats.contains(&"atom") {
            variants.push("atom");
        }
        let formats_template = formats_only_render_template(controller, &a.name, true);
        let (_, deferred_tail) = lower_action_body(
            &nil_body,
            controller,
            a.name.as_str(),
            privs,
            params_privs,
            json_helpers,
            /*is_public=*/ true,
            params_specs,
            assocs,
            &variants,
            view_ivars,
            partials,
            format_breadth,
            shadows,
            route_id_segments,
            /*defer_implicit_render=*/ true,
            /*can_respond_via_helper=*/ false,
            /*may_be_fresh=*/ false,
            None,
            formats_template.as_ref(),
            &inheritor_modules,
            /*preserve_named_layout=*/ false,
            is_overlaid,
            &overridden_below,
            &ancestor_modules, &[]);
        if let Some(tail) = deferred_tail {
            arms.push(crate::expr::Arm {
                pattern: crate::expr::Pattern::Lit {
                    value: Literal::Str { value: a.name.as_str().to_string() },
                },
                guard: None,
                body: tail,
            });
        }
    }
    let body = if arms.is_empty() {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
    } else {
        let scrutinee = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("action_name"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        Expr::new(Span::synthetic(), ExprNode::Case { scrutinee, arms })
    };
    let signature = crate::lower::typing::fn_sig(vec![], Ty::Nil);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Private,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("default_render"),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(signature),
        effects: crate::effect::EffectSet::default(),
        enclosing_class: Some(controller.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// The type a literal default gives its parameter; `None` for anything
/// that is not a plain literal (the slot then stays gradual).
fn default_literal_ty(d: &Expr) -> Option<Ty> {
    match &*d.node {
        ExprNode::Lit { value } => Some(match value {
            Literal::Bool { .. } => Ty::Bool,
            Literal::Int { .. } => Ty::Int,
            Literal::Float { .. } => Ty::Float,
            Literal::Str { .. } => Ty::Str,
            Literal::Sym { .. } => Ty::Sym,
            Literal::Nil => Ty::Nil,
            _ => return None,
        }),
        _ => None,
    }
}

/// `a | b`, flattening unions and dropping a duplicate.
fn union_with(a: Ty, b: Ty) -> Ty {
    let mut variants: Vec<Ty> = Vec::new();
    for t in [a, b] {
        match t {
            Ty::Union { variants: vs } => variants.extend(vs),
            other => variants.push(other),
        }
    }
    let mut out: Vec<Ty> = Vec::new();
    for v in variants {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    if out.len() == 1 { out.pop().unwrap() } else { Ty::Union { variants: out.into() } }
}

/// Each signature slot takes the kind its `def` declares. A param with
/// a default is OPTIONAL — rendered `?T name` in the RBS — or a caller
/// that leaves it out does not bind; a keyword left `Required` is a
/// positional in the `.rbs`, so the sidecar disagrees with the `def`
/// beside it and spinel binds the call's kwargs Hash to the first slot.
fn mark_param_kinds(sig: Ty, params: &[Param]) -> Ty {
    match sig {
        Ty::Fn(mut fn_ty) => {
            for (tp, p) in fn_ty.params.iter_mut().zip(params) {
                tp.kind = p.ty_kind();
            }
            Ty::Fn(fn_ty)
        }
        other => other,
    }
}

/// Apply the controller-body rewrite pipeline in declared order:
///
/// 1. `unwrap_respond_to` — drop `respond_to do |format| format.html
///    {…}; format.json {…} end` wrappers, keeping the HTML branch.
/// 2. `synthesize_implicit_render` — append `render :<action>` when
///    the body has no top-level terminal (Rails' implicit-render).
/// 3. `rewrite_render_to_views` — `render :sym, **kw` →
///    `render(Views::<Module>.<sym>(<ivars>), **kw)`. Uses the action's
///    ivar scope (body + every `before_action` filter target that fires)
///    to determine the positional args of the Views call.
/// 4. `rewrite_params` — `params` → `@params`, `params.expect(...)` →
///    indexed/require-permit forms.
/// 5. `rewrite_redirect_to` — polymorphic `redirect_to @x` →
///    `redirect_to(RouteHelpers.<x>_path(@x.id), ...)`.
/// 6. `rewrite_assoc_through_parent` — `@parent.assoc.build(args)` →
///    3-statement `attrs = …; attrs[:fk] = @parent.id; @x = Class.new(attrs)`.
///    `@parent.assoc.find(args)` → `@x = Class.find(args); if @x.fk !=
///    @parent.id; head(:not_found); return; end`.
/// 7. `rewrite_drop_includes` — drop `.includes(…)` from method chains.
///    Spinel has no relation-level eager-load; access is lazy by default.
/// 8. `rewrite_order_to_sort_by` — `<recv>.order(field: dir)` →
///    `<recv'>.sort_by { |a| a.field.to_s }<.reverse>` (`<recv'>` =
///    recv with `.all` prepended if recv is a bare Const).
/// 9. `rewrite_params_helpers_to_h` — wrap bare `<x>_params` calls with
///    `.to_h`. Spinel's strong-params chain returns a Parameters-like
///    object; model constructors expect a plain Hash.
/// 10. `rewrite_destroy_bang` — `<recv>.destroy!` → `<recv>.destroy`.
///    Spinel's runtime model has only one destroy variant.
/// 11. `rewrite_controller_route_helpers` — bare `<x>_path` →
///    `RouteHelpers.<x>_path` (covers `articles_path` and the like that
///    appear outside redirect_to's first arg), and `<x>_url` →
///    `url_from_path(RouteHelpers.<x>_path)`, the absolute URL.
///
/// Run in this order because each pass leaves the IR in a shape the
/// next pass expects: render-views needs the synthesized symbol-form
/// call to rewrite; redirect_to rewrite needs the bare ivar before
/// route_helpers prefixes it; route_helpers needs to skip already-
/// rewritten `RouteHelpers.x_path(...)` calls (they have a recv now).
fn action_formals(a: &Action) -> Vec<Symbol> {
    let named = a.params.fields.keys().chain(a.opt_params.iter().map(|(name, _)| name)).chain(a.kw_params.iter().map(|(name, _)| name));
    named.chain(&a.kwrest_param).chain(&a.block_param).chain(&a.rest_param).cloned().collect()
}

fn lower_action_body(
    body: &Expr,
    controller: &Controller,
    action_name: &str,
    privs: &[Action],
    params_privs: &[Action],
    json_helpers: &std::collections::BTreeMap<Symbol, ClassId>,
    is_public: bool,
    params_specs: &ParamsSpecs,
    assocs: &crate::lower::scope_chain::AssocRegistry,
    variants: &[&str],
    view_ivars: &ViewIvarMap,
    partials: &PartialMap,
    format_breadth: FormatBreadth,
    shadows: &crate::det::HashSet<Symbol>,
    route_id_segments: &crate::det::HashMap<String, Vec<bool>>,
    defer_implicit_render: bool,
    can_respond_via_helper: bool,
    may_be_fresh: bool,
    inherited_params_spec: Option<&ParamsSpec>,
    formats_only_render: Option<&Symbol>,
    inheritor_modules: &[String],
    preserve_named_layout: bool,
    overlaid: bool,
    // Method names a subclass redefines (`descendant_method_names`).
    overridden_below: &crate::det::HashSet<Symbol>,
    // The Views modules of this controller's ancestors, nearest first,
    // where a bare partial name is looked up after its own.
    ancestor_modules: &[String],
    formals: &[Symbol],
) -> (Expr, Option<Expr>) {
    // BEFORE everything else: this turns a helper the permit recognizer
    // could not read into one that yields the params class, so every
    // rewrite below sees the shape it expects.
    let body = &match inherited_params_spec {
        Some(spec) => self::params::lower_overriding_params_helper(body, spec),
        None => {
            let mut copy = body.clone();
            crate::lower::params_permit::rewrite_bare_permits(&mut copy);
            copy
        }
    };
    // BEFORE the render rewrite: `render formats: :svg` becomes the
    // internal `render :<action>, format: :svg` that pass already binds.
    let body = &match formats_only_render {
        Some(template) => {
            let mut copy = body.clone();
            resolve_formats_only_render(&mut copy, template);
            copy
        }
        None => body.clone(),
    };
    let unwrapped = crate::lower::controller::body::unwrap_respond_to_for_action(
        body,
        format_breadth,
        crate::lower::controller::body::ActionFormats {
            action: is_public.then_some(action_name),
            variants,
            html_template: view_ivars
                .contains_key(&(views_module_name(controller).unwrap_or_default(), action_name.to_string())),
        },
    );
    // `is_public` gates the SYNTHESIS — a private helper's caller does
    // the rendering, so nothing is appended to its body — and nothing
    // else. The render REWRITE runs on both: a private helper that
    // calls `render_to_string(partial: "x", locals: {…})` needs the
    // same def-site binding a public action's `render partial:` gets,
    // and campfire writes exactly that (`each_user_and_html_for`
    // renders the room partial ONCE and broadcasts the string to each
    // member). Gating the rewrite too left `render_to_string` standing
    // in the emit as an undefined method — the doc on `action_to_method`
    // has always said "implicit-render synthesis", which is the
    // behaviour this restores.
    // Synthesized even when it is going to be MOVED: the tail has to
    // ride every rewrite below with the rest of the body — the render
    // rewrite in particular, which is what turns `render :create` into
    // `Views::Messages.create_turbo_stream(@message, …)` using this
    // action's ivar scope. Building it in the dispatcher instead emitted
    // a bare `render(:create)` that resolves to nothing.
    // Does this body respond through a private HELPER? `contains_terminal`
    // recognizes only a literal `render`/`redirect_to`/`head`, so a body
    // whose whole job is to pick a helper — campfire's avatar `show`
    // choosing between `send_webp_blob_file`, `render_default_bot` and
    // `render_initials` — looked terminal-free and got the UNGUARDED
    // synthesized tail. It then raised MissingTemplate over the response
    // the helper had just produced.
    //
    // The always-guarded shape is the fix and costs one `performed?`
    // check. Gated on actually calling such a helper rather than applied
    // everywhere, so a body with no terminal anywhere keeps the bare tail
    // it has always emitted.
    let default_render_sym = Symbol::from("default_render");
    let responds_via_helper = can_respond_via_helper
        || body_calls_method(body, &default_render_sym)
        || privs
            .iter()
            .any(|p| {
                (has_toplevel_terminal(&p.body) || body_calls_method(&p.body, &default_render_sym))
                    && body_calls_method(body, &p.name)
            });
    // Does ANY template exist for this action, in any format?
    //
    // Rails' `default_render` splits three ways and only the last is a
    // 204: a template for THIS format renders it; templates in OTHER
    // formats but not this one raise `ActionController::UnknownFormat`;
    // no template at all logs "No template found" and heads
    // `:no_content`. Asking only about HTML collapsed the middle case
    // into the last and turned a turbo_stream-only action's HTML branch
    // into a 204 — which `turbo_stream_views.rs` caught, correctly.
    //
    // So the raise stands whenever the action has SOME template, which
    // keeps that middle case at its current approximation (MissingTemplate
    // where Rails says UnknownFormat — a closer answer is its own change).
    // Only a genuinely templateless action, like campfire's
    // `Messages::Boosts#destroy`, reaches `head :no_content`.
    let module_key = views_module_name(controller).unwrap_or_default();
    let any_template_exists = view_ivars
        .contains_key(&(module_key.clone(), action_name.to_string()))
        || variants.iter().any(|v| {
            view_ivars.contains_key(&(module_key.clone(), format!("{action_name}_{v}")))
        });
    let html_exists = view_ivars.contains_key(&(module_key.clone(), action_name.to_string()));
    let base = if !is_public {
        unwrapped
    } else if defer_implicit_render {
        // Always guarded — see `synthesize_deferred_implicit_render`.
        // The tail is about to move to the dispatcher because something else
        // (a subclass past `super`) may respond.
        synthesize_deferred_implicit_render(
            &unwrapped, action_name, variants, any_template_exists, html_exists, format_breadth.negotiates,
        )
    } else if responds_via_helper {
        crate::lower::controller::body::synthesize_guarded_implicit_render(
            &unwrapped, action_name, variants, any_template_exists, html_exists, format_breadth.negotiates,
        )
    } else {
        crate::lower::controller::body::synthesize_implicit_render_with_html(
            &unwrapped, action_name, variants, any_template_exists, html_exists, format_breadth.negotiates, may_be_fresh,
        )
    };
    let module_name = views_module_name(controller);
    // Lower polymorphic `location: @ivar` BEFORE `rewrite_render_to_views`
    // so option hoisting captures the lowered route expression (in original
    // source evaluation order) instead of turning `@ivar` into a temp var
    // that the location pass would no longer recognize.
    let with_location_pre = rewrite_response_location_kwarg(&base, route_id_segments);
    let with_render = {
        let ivars = ivars_in_scope(controller, action_name, &with_location_pre, privs);
        rewrite_render_to_views(
            &with_location_pre,
            module_name.as_deref(),
            &ivars,
            view_ivars,
            partials,
            action_name,
            is_public,
            preserve_named_layout,
            inheritor_modules,
            overlaid,
            ancestor_modules, formals)
    };

    // Keep the post-render pass too for any `head`/`render` forms produced
    // during lowering; already-lowered `RouteHelpers.*_path(...)` expressions
    // are `Send` nodes and pass through untouched.
    let with_response_location = rewrite_response_location_kwarg(&with_render, route_id_segments);
    let with_response_location = inertia::encode_inertia_values(&with_response_location);
    let with_nested_params = self::params::rewrite_nested_lookups(
        &with_response_location, params_privs, json_helpers, params_specs,
    );
    let with_params = rewrite_params(&with_nested_params, format_breadth.json_any);
    // After bare `params.expect(...)` / `params.require(:r).permit(...)`
    // canonicalize via `rewrite_params`, replace each permit chain with
    // the typed factory `<Resource>Params.from_raw(@params)`. The
    // controller's `<resource>_params` helper body becomes that single
    // call; downstream call sites see a typed value, not a Hash.
    let with_typed_params =
        self::params::rewrite_to_from_raw(&with_params, params_specs, format_breadth.raises_param_missing);
    let with_typed_params = if format_breadth.raises_param_missing {
        self::params::read_permitted_locals(self::params::refuse_missing_keys(with_typed_params), params_privs, params_specs)
    } else {
        with_typed_params
    };
    let with_typed_params = self::params::rewrite_params_writes(
        &with_typed_params, params_privs, params_specs, &controller.name,
    );
    let with_redirects = rewrite_redirect_to(&with_typed_params, shadows, route_id_segments);
    // Rewrite `<Model>.new(<resource>_params)` → `<Model>.from_params(<resource>_params)`
    // BEFORE the assoc-through-parent rewrite, so the build path picks
    // up the typed factory shape rather than the legacy attrs-Hash.
    let with_from_params =
        rewrite_model_new_to_from_params(&with_redirects, params_privs, params_specs);
    // `@user.update user_params` — retarget to the typed method sized to
    // that helper's permit list. Plain `update` is Rails' attribute-Hash
    // contract and no longer takes a params object.
    let with_from_params =
        rewrite_update_to_typed_variant(&with_from_params, params_privs, params_specs);
    let with_from_params =
        rewrites::rewrite_assign_to_typed_variant(&with_from_params, params_privs, params_specs);
    let with_assoc =
        rewrite_assoc_through_parent_typed(&with_from_params, params_privs, params_specs, assocs);
    // The legacy chain rewrites (`rewrite_drop_includes` +
    // `rewrite_order_to_sort_by`) used to land here. They've moved
    // to a post-typing pass in the per-method loop so the Arel pass
    // gets first crack at the original chain shape. Legacy stays as
    // a fallback for anything Arel doesn't recognize. See
    // project_arel_compile_time_first.md.
    let with_destroy = rewrite_destroy_bang(&with_assoc);
    let with_destroy = rewrites::rewrite_request_format(&with_destroy);
    let with_routes =
        rewrite_controller_route_helpers(&with_destroy, shadows, route_id_segments);
    // Some rewrites (rewrite_assoc_through_parent in particular)
    // produce nested Seqs — `Seq { ..., Seq { stmts }, ... }`. The
    // body-typer's Seq walker only propagates ivar bindings from
    // immediate-child Assigns; nested Seqs swallow their own
    // bindings. Splice nested Seqs into their parent so each
    // assignment is visible to subsequent siblings.
    let mut lowered = flatten_seqs(&with_routes);
    // Not only this class's own helpers: an inherited one (`params_privs`) answers the same String-keyed hash.
    let mut filtered = crate::lower::params_permit::filtered_permit_helpers(privs);
    filtered.extend(crate::lower::params_permit::filtered_permit_helpers(params_privs));
    crate::lower::params_permit::stringify_filtered_helper_reads(&mut lowered, &filtered);
    // A helper the class defines itself is judged by its own body: an override answering a plain Hash shadows an
    // ancestor's permit, so only the inherited helpers this class does not define come from `params_privs`.
    let mut permitted = crate::lower::params_permit::permitted_helpers(privs);
    let inherited: Vec<Action> =
        params_privs.iter().filter(|a| !privs.iter().any(|p| p.name == a.name)).cloned().collect();
    permitted.extend(crate::lower::params_permit::permitted_helpers(&inherited));
    // And a subclass that redefines one runs this body with its own: `allowed_attrs.fetch("title")` in an inherited
    // action reads the subclass's Hash, so only a helper no subclass redefines counts.
    permitted.retain(|name| !overridden_below.contains(name));
    crate::lower::params_permit::symbolize_permitted_helper_reads(&mut lowered, &permitted);
    if !defer_implicit_render {
        return (lowered, None);
    }
    // Split the synthesized tail back off, now that it has been through
    // every rewrite the body had. It is the LAST statement — that is
    // where `synthesize_implicit_render`'s `append_statement` put it —
    // and it is only ever split off an action the synthesis actually
    // appended to, so a body that already terminated keeps its shape.
    split_trailing_statement(lowered)
}

/// `Seq { a, b, tail }` → `(Seq { a, b }, Some(tail))`. Anything that is
/// not a multi-statement Seq is returned untouched with no tail: the
/// synthesis appends, so a body it declined to touch has nothing to give
/// back.
fn split_trailing_statement(body: Expr) -> (Expr, Option<Expr>) {
    let ExprNode::Seq { exprs } = &*body.node else {
        return (body, None);
    };
    if exprs.len() < 2 {
        return (body, None);
    }
    let mut rest = exprs.clone();
    let tail = rest.pop().expect("len >= 2");
    let mut trimmed = Expr::new(body.span, ExprNode::Seq { exprs: rest });
    trimmed.ty = body.ty.clone();
    trimmed.effects = body.effects.clone();
    (trimmed, Some(tail))
}

/// Splice nested `Seq` nodes into their parent: `Seq { ..., Seq {
/// stmts }, ... }` becomes `Seq { ..., stmts..., ... }`. Recursive
/// so deeper nesting flattens too.
fn flatten_seqs(expr: &Expr) -> Expr {
    use crate::expr::ExprNode;
    fn flatten(e: &Expr) -> Expr {
        let new_node = match &*e.node {
            ExprNode::Seq { exprs } => {
                let mut flat: Vec<Expr> = Vec::new();
                for child in exprs.iter().map(flatten) {
                    if let ExprNode::Seq { exprs: inner } = &*child.node {
                        flat.extend(inner.iter().cloned());
                    } else {
                        flat.push(child);
                    }
                }
                ExprNode::Seq { exprs: flat }
            }
            ExprNode::If { cond, then_branch, else_branch } => ExprNode::If {
                cond: flatten(cond),
                then_branch: flatten(then_branch),
                else_branch: flatten(else_branch),
            },
            ExprNode::Send { recv, method, args, block, parenthesized } => ExprNode::Send {
                recv: recv.as_ref().map(flatten),
                method: method.clone(),
                args: args.iter().map(flatten).collect(),
                block: block.as_ref().map(flatten),
                parenthesized: *parenthesized,
            },
            ExprNode::Apply { fun, args, block } => ExprNode::Apply {
                fun: flatten(fun),
                args: args.iter().map(flatten).collect(),
                block: block.as_ref().map(flatten),
            },
            ExprNode::Lambda { rest_param, extra_params, params, block_param, block_locals, body, block_style } => ExprNode::Lambda { rest_param: rest_param.clone(), extra_params: extra_params.clone(),
                params: params.clone(),
                block_param: block_param.clone(),
                block_locals: block_locals.clone(),
                body: flatten(body),
                block_style: *block_style,
            },
            ExprNode::Assign { target, value } => ExprNode::Assign {
                target: target.clone(),
                value: flatten(value),
            },
            // Leaves and other composites pass through unchanged for now —
            // nested Seqs only come from the assoc rewrite and live at
            // top-level positions inside Seq/If/Lambda bodies. Extend
            // this when other rewrites introduce inner Seqs in different
            // positions.
            _ => return e.clone(),
        };
        Expr {
            span: e.span,
            node: Box::new(new_node),
            ty: e.ty.clone(),
            effects: e.effects.clone(),
            leading_blank_line: e.leading_blank_line,
            cold: e.cold.clone(),
            decisions: e.decisions,
        }
    }
    flatten(expr)
}

#[cfg(test)]
mod descendant_index_tests {
    use super::*;

    #[test]
    fn descendants_and_method_names_match_ancestor_chain_across_hierarchy_and_cycles() {
        let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
            ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\n  def base; end\nend\n"),
            ("app/controllers/admin_controller.rb", "class AdminController < ApplicationController\n  def admin_only; end\nend\n"),
            ("app/controllers/users_controller.rb", "class UsersController < AdminController\n  def index; end\n  def show; end\nend\n"),
            ("app/controllers/leaf_controller.rb", "class LeafController < ApplicationController\n  def ping; end\nend\n"),
            ("app/controllers/cycle_a_controller.rb", "class CycleAController < ActionController::Base\n  def a; end\nend\n"),
            ("app/controllers/cycle_b_controller.rb", "class CycleBController < ActionController::Base\n  def b; end\nend\n"),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ]
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        for c in &mut app.controllers {
            if c.name.0.as_str() == "CycleAController" {
                c.parent = Some(ClassId(Symbol::from("CycleBController")));
            } else if c.name.0.as_str() == "CycleBController" {
                c.parent = Some(ClassId(Symbol::from("CycleAController")));
            }
        }
        let all = &app.controllers;
        for c in all {
            let expected: Vec<&ClassId> = all
                .iter()
                .filter(|sub| ancestor_chain(sub, all).iter().any(|p| p.name == c.name))
                .map(|sub| &sub.name)
                .collect();
            let got: Vec<&ClassId> = descendants(c, all).into_iter().map(|sub| &sub.name).collect();
            assert_eq!(got, expected, "descendants mismatch for {:?}", c.name);
            assert_eq!(has_subclasses(c, all), !expected.is_empty(), "has_subclasses mismatch for {:?}", c.name);
            let expected_methods: crate::det::HashSet<Symbol> = all
                .iter()
                .filter(|sub| ancestor_chain(sub, all).iter().any(|p| p.name == c.name))
                .flat_map(|sub| sub.actions().map(|a| a.name.clone()))
                .collect();
            assert_eq!(descendant_method_names(c, all), expected_methods);
        }
    }
}
