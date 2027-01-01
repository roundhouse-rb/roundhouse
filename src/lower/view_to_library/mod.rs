//! Lower a `View` (compiled-ERB IR) into a `LibraryClass` whose body is
//! one `module_function`-style class method per view, with bodies in
//! spinel-blog shape:
//!
//!   io = String.new
//!   io << ViewHelpers.turbo_stream_from("articles")
//!   ViewHelpers.content_for_set(:title, "Articles")
//!   if !articles.empty?
//!     articles.each { |a| io << Views::Articles.article(a) }
//!   end
//!   io
//!
//! Helper-call rewrites (`turbo_stream_from` → `ViewHelpers.turbo_stream_from`,
//! `link_to text, url` → `ViewHelpers.link_to(text, RouteHelpers.<x>_path(...))`,
//! auto-escape on bare interpolation, …) and render-partial dispatch
//! happen here so per-target emitters consume canonical IR — the same
//! rationale as `model_to_library` and `controller_to_library`.
//!
//! Scope of this first slice: the helpers needed by `articles/index.html.erb`
//! (turbo_stream_from, content_for setter, link_to with path-helper URL,
//! render @collection, `.any?`-style predicates, html_escape on bare
//! interpolation). FormBuilder/form_with capture, content_for capture,
//! errors-field predicates, and conditional-class composition land in
//! follow-on slices once their forcing fixtures are exercised.

mod predicates;
pub mod app_helpers;
mod extra_params;
mod walker;
pub(crate) mod form_wrapper;
pub(crate) mod helpers;
mod partial;
mod form_with;
pub(crate) mod form_builder;
pub(crate) use form_builder::simplify_class_array_pub as simplify_class_array;
pub(crate) mod turbo_drive;
pub(crate) mod turbo_frames;
pub(crate) mod attr_parts;
pub(crate) mod hoist_constants;

/// Largest `cached: true` collection that skips the store (`length > N`
/// takes the concat-cache path). Named for the exclusive bound: length
/// 8 is uncached, 9 is the first cached size.
pub const MAX_UNCACHED_COLLECTION_LENGTH: i64 = 8;

use crate::App;
use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver, Param, View};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, InterpPart, IrHint, LValue, Literal};
use crate::ident::{ClassId, Symbol, VarId};
use crate::naming::{camelize_path, last_segment, singularize, snake_case};
use crate::span::Span;

use self::extra_params::{drop_closure_names, flash_params, rewritten_extras};

pub(crate) use self::extra_params::{flash_param_in_scope, flash_slot_of, local_key_of};
pub(crate) use self::walker::link_to_if_params_shadowing_nested_locals;
use self::form_wrapper::{FormWrapperHelper, form_wrapper_helpers};
use self::walker::walk_body;

thread_local! {
    static LAZY_LAYOUT_BODY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn lazy_layout_body() -> bool {
    LAZY_LAYOUT_BODY.with(|c| c.get())
}

pub(crate) fn with_lazy_layout_body<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            LAZY_LAYOUT_BODY.with(|c| c.set(self.0));
        }
    }
    let prev = LAZY_LAYOUT_BODY.with(|c| c.replace(enabled));
    let _reset = Reset(prev);
    f()
}

/// Bulk entry: lower every view, then type their bodies against a
/// shared registry so dispatch on framework helpers (ViewHelpers,
/// RouteHelpers, Inflector), sibling view modules, and model classes
/// resolves end-to-end. `extras` typically carries the model + view
/// ClassInfo entries the model lowerer built; this entry adds the
/// framework runtime stubs (ViewHelpers/RouteHelpers/Inflector/String)
/// before typing.
///
/// For per-view typing-isolated calls (tests/probes that don't have
/// a registry to share), the single-view entry below still works
/// and will run its own internal typing pass.
pub fn lower_views_to_library_classes(
    views: &[View],
    app: &App,
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
) -> Vec<LibraryClass> {
    let vctx = ViewLowerCtx::new(app);
    let mut lcs = preliminary_view_classes(views, &vctx);
    type_view_library_classes(&mut lcs, app, extras);
    lcs
}

/// Untyped view classes used only to seed model/controller registries
/// with `Views::*` method signatures. Body typing happens later in
/// [`type_view_library_classes`]. Callers that already built a
/// [`ViewLowerCtx`] should use this instead of a second `ViewLowerCtx::new`
/// plus a typed `lower` walk — signatures do not need typed bodies.
pub fn preliminary_view_classes(views: &[View], vctx: &ViewLowerCtx<'_>) -> Vec<LibraryClass> {
    views
        .iter()
        .filter(|v| crate::lower::view::lowers_through_view_path(v))
        .map(|v| vctx.lower_untyped(v))
        .collect()
}

/// Type untyped view LibraryClasses against a merged extras registry.
/// Mutates `lcs` in place so a preliminary untyped pass can be reused
/// instead of constructing the classes a second time.
pub fn type_view_library_classes(
    lcs: &mut Vec<LibraryClass>,
    app: &App,
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
) {
    // Merge: caller extras + framework runtime stubs + view modules
    // themselves (so cross-view dispatch like Views::Articles.article
    // resolves from one view to another).
    let mut classes: crate::det::HashMap<ClassId, crate::analyze::ClassInfo> =
        crate::det::HashMap::default();
    for (id, info) in extras {
        classes.insert(id, info);
    }
    insert_framework_stubs(&mut classes);
    insert_route_helper_stubs(&mut classes, app);
    for lc in lcs.iter() {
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
        // Also register a last-segment alias for the typer's
        // Const-path resolver.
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

    // A bare `<x>_path` that is NOT in URL position — campfire's
    // `rails_blob_path` inside a `data:` hash — never met
    // `route_helperize`, and reached the emit calling a method nothing
    // defines. Here, after every pass that pattern-matches the bare
    // shape in URL position, is the last moment the two spellings can
    // be made one.
    crate::lower::route_helper_receiver::qualify_lcs(lcs, app);

    let empty_ivars: crate::det::HashMap<Symbol, crate::ty::Ty> =
        crate::det::HashMap::default();
    for lc in lcs.iter_mut() {
        for method in lc.methods_mut() {
            crate::lower::typing::type_method_body(method, &classes, &empty_ivars);
        }
    }
    if let Some(slugs) = crate::lower::route_slugs::RouteSlugs::of(app) {
        slugs.project_classes(lcs, |method| crate::lower::typing::type_method_body(method, &classes, &empty_ivars));
    }
}

/// Migration entry point: lower views to `LibraryFunction`s, the
/// canonical post-lowering shape for module-callable artifacts.
/// Each template becomes one function whose `module_path` matches
/// the view directory (`["Views", "Articles"]`) and whose `name` is
/// the template's method name (`"article"`, `"index"`, etc.).
///
/// Implemented as a flattener over the existing class-shaped
/// lowerer — typing, framework stubs, registry merging are all
/// shared. The shape change happens at the boundary, not in the
/// body-typing core.
pub fn lower_views_to_library_functions(
    views: &[View],
    app: &App,
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
) -> Vec<crate::dialect::LibraryFunction> {
    let lcs = lower_views_to_library_classes(views, app, extras);
    flatten_lcs_to_functions(&lcs)
}

/// Pivot LibraryClass methods into LibraryFunctions. Every method
/// (always class-method on a view module) becomes a standalone
/// function whose module_path is the LC name split on `::`.
///
/// Public so the TS emit can stage migration without changing the
/// body-typer registry shape — `extras_from_lcs` keeps consuming the
/// class form, while emit walks the function form.
pub fn flatten_lcs_to_functions(
    lcs: &[LibraryClass],
) -> Vec<crate::dialect::LibraryFunction> {
    let mut out = Vec::with_capacity(lcs.len());
    for lc in lcs {
        let module_path: Vec<Symbol> = lc
            .name
            .0
            .as_str()
            .split("::")
            .map(Symbol::from)
            .collect();
        for m in lc.methods() {
            out.push(crate::dialect::LibraryFunction {
                module_path: module_path.clone(),
                name: m.name.clone(),
                params: m.params.clone(),
                unsupported_formals: m.unsupported_formals,
                has_anonymous_block: m.has_anonymous_block,
                body: m.body.clone(),
                signature: m.signature.clone(),
                effects: m.effects.clone(),
                is_async: m.is_async,
            });
        }
    }
    out
}

/// Single-view entry point — kept for tests/probes. Runs an internal
/// body-typing pass with an empty registry; for whole-app emit where
/// cross-class dispatch matters, use `lower_views_to_library_classes`.
///
/// `app` is consulted only for known model names (so view args can be
/// typed implicitly downstream) and for FK resolution; the lowering is
/// otherwise pure.
/// Whole-app inputs the per-view lowering consumes — render-tree
/// closures, dynamic-partial pools, partial contracts, locals-key
/// unions, model-derived read sets. Building each of these walks the
/// entire app, so recomputing them per view made view lowering
/// quadratic (the mastodon playground transpile blew its 30s budget).
/// Construct ONCE per app and lower every view through it; the
/// single-view `lower_view_to_library_class` wrapper stays for
/// one-off callers (dump_ir, tests).
pub struct ViewLowerCtx<'a> {
    app: &'a App,
    known_models: Vec<String>,
    closures: std::rc::Rc<crate::det::HashMap<ViewKey, Vec<Symbol>>>,
    /// See the ViewCtx field of the same name.
    view_formats: std::rc::Rc<crate::det::HashSet<(ViewKey, ViewKind, String)>>,
    dyn_pools: std::rc::Rc<crate::det::HashMap<(String, Symbol), Vec<DynPoolEntry>>>,
    /// Whether every Hash the controllers assign to the ivar is collapsed to a partial's name ([`render_options_name`]).
    render_options_ivars: crate::det::HashMap<Symbol, bool>,
    partial_stems: std::rc::Rc<PartialStems>,
    /// Partials whose body renders a `file_field` — see
    /// `ViewCtx::multipart_partials`.
    multipart_partials: std::rc::Rc<crate::det::HashSet<ViewKey>>,
    partial_extras: std::rc::Rc<crate::det::HashMap<(String, String), Vec<String>>>,
    /// See [`request_context_views`].
    request_context: std::rc::Rc<crate::det::HashSet<String>>,
    locals_keys: crate::det::HashMap<(String, String), Vec<String>>,
    /// See [`ivar_record_partials`].
    ivar_records: std::rc::Rc<crate::det::HashSet<ViewKey>>,
    reference_reads: std::rc::Rc<crate::det::HashSet<String>>,
    model_classes: std::rc::Rc<crate::det::HashSet<String>>,
    reference_targets: std::rc::Rc<crate::det::HashMap<String, String>>,
    nested_record_classes: std::rc::Rc<crate::det::HashMap<(String, String), String>>,
    nilable_scalar_reads: std::rc::Rc<crate::det::HashSet<String>>,
    html_safe_methods: std::rc::Rc<HtmlSafeMarks>,
    model_singulars: std::rc::Rc<crate::det::HashSet<String>>,
    model_lineage: std::rc::Rc<crate::det::HashMap<String, Vec<String>>>,
    slug_models: std::rc::Rc<crate::det::HashSet<String>>,
    sti_route_stems: std::rc::Rc<crate::det::HashMap<String, Vec<String>>>,
    sti_named_by_row: std::rc::Rc<crate::det::HashMap<String, Vec<(String, String)>>>,
    bool_readers: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    int_readers: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    scalar_columns: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    column_names: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    kept_empty_columns: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    time_columns: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    store_readers:
        std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    partial_form_bindings: crate::det::HashMap<ViewKey, PartialFormBinding>,
    route_helper_names: std::rc::Rc<crate::det::HashSet<String>>,
    app_helper_names: std::rc::Rc<crate::det::HashSet<String>>,
    view_context_helpers: std::rc::Rc<crate::det::HashSet<String>>,
    custom_turbo_stream_actions: std::rc::Rc<crate::det::HashSet<String>>,
    direct_route_helpers: std::rc::Rc<crate::det::HashSet<String>>,
    i18n: std::rc::Rc<crate::i18n::FormI18n>,
    /// Generated RouteHelpers function name -> how many REQUIRED
    /// positionals it takes. See the ViewCtx field of the same name.
    route_helper_arity: std::rc::Rc<crate::det::HashMap<String, usize>>,
    /// Generated RouteHelpers function name -> maximum positional arity
    /// (required + optional path segments, excluding keyword/rest params).
    route_helper_max_arity: std::rc::Rc<crate::det::HashMap<String, usize>>,
    /// Partials with a `<%# locals: (…) -%>` header, keyed by ViewKey →
    /// their declared keyword locals (excluding the first/positional
    /// record). Render call sites consult it to bind provided locals by
    /// name and to suppress convention closure-threading.
    strict_locals: std::rc::Rc<crate::det::HashMap<ViewKey, StrictLocalsContract>>,
    /// Non-partial, non-layout template locals: union of `<%# locals: (...) %>`
    /// declarations on the template and `locals: { ... }` keys passed by
    /// controller `render` calls targeting it, keyed by `(module, base_stem)`.
    template_locals_keys: crate::det::HashMap<(String, String), Vec<String>>,
    /// Partials whose body has a bare `yield` (`yielding_partials`).
    yielding_partials: std::rc::Rc<crate::det::HashSet<ViewKey>>,
    /// For a partial rendered as a COLLECTION with an explicit name, the
    /// local its callers bind each element to — `as:` when given, else
    /// the partial's own base name. Rails' rule, read off the call site;
    /// absent for every partial nobody renders that way, which then keeps
    /// the dir-singular convention arg.
    collection_element_locals: std::rc::Rc<crate::det::HashMap<ViewKey, String>>,
    /// Helper methods that are a thin wrapper around a BUILDER-YIELDING
    /// form helper (see [`form_wrapper_helpers`]).
    form_wrappers: std::rc::Rc<crate::det::HashMap<String, FormWrapperHelper>>,
    builder_overrides: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    hidden_autocomplete: bool,
    nested_attributes: std::rc::Rc<crate::det::HashMap<(String, String), bool>>,
    /// See the ViewCtx field of the same name. Off unless the emitter
    /// opts in with [`ViewLowerCtx::observe_form_with_entry`].
    form_with_entry: bool,
    /// See the ViewCtx field of the same name. On for the Ruby/JRuby
    /// targets (`app.native_object_extend`), where `ActionView::ViewHelpers`
    /// can render a form builder field whose field name is computed at
    /// render time (`form.label "credentials_#{field.key}"`,
    /// `cred.text_field field.key.to_sym`).
    dynamic_form_fields: bool,
    app_has_custom_any: bool,
    app_has_custom_none: bool,
    app_has_own_blank: bool,
    ground_blank_calls: bool,
    model_param_keys: std::rc::Rc<crate::det::HashMap<String, String>>,
}

impl<'a> ViewLowerCtx<'a> {
    /// For the Ruby family, whose controllers assign the partial's name in the Hash's place.
    pub(crate) fn collapse_render_options(mut self) -> Self {
        self.render_options_ivars = render_options_ivars(&self.app.controllers);
        self
    }

    pub fn new(app: &'a App) -> Self {
        // The GENERATED helpers, surveyed once for both the name set and
        // the arity map — read off the lowered functions rather than
        // re-derived from the route table, so the two can't drift.
        // Arity is the count of REQUIRED positionals: a `(.:format)`
        // suffix, a Rails optional group, a `scope defaults:` segment and
        // the query-param keywords all arrive with defaults, and none of
        // them is an argument a member-path call site has to fill.
        let route_helpers: Vec<(String, usize, usize)> =
            crate::lower::lower_routes_to_library_functions(app)
                .into_iter()
                .map(|f| {
                    let required = f
                        .params
                        .iter()
                        .filter(|p| p.default.is_none() && !p.keyword && !p.rest)
                        .count();
                    let max_pos = f
                        .params
                        .iter()
                        .filter(|p| !p.keyword && !p.rest && !p.forwarding)
                        .count();
                    (f.name.as_str().to_string(), required, max_pos)
                })
                .collect();
        let known_models: Vec<String> = app.models.iter().map(|m| m.name.0.as_str().to_string()).collect();
        let element_locals = collection_element_locals(&app.views, app);
        let yielding = yielding_partials(&app.views, &element_locals, &known_models);
        Self {
            app,
            model_param_keys: std::rc::Rc::new(app.models.iter().map(|m| &m.name)
                .chain(app.library_classes.iter().map(|c| &c.name))
                .map(|id| (id.0.as_str().to_owned(), app.model_param_key(id.0.as_str()))).collect()),
            known_models,
            closures: std::rc::Rc::new(view_ivar_closures(&app.views, &app.controllers)),
            view_formats: std::rc::Rc::new(view_formats(&app.views)),
            dyn_pools: std::rc::Rc::new(dynamic_partial_pools(&app.controllers)),
            render_options_ivars: Default::default(),
            partial_stems: std::rc::Rc::new(PartialStems::of(&app.views)),
            multipart_partials: std::rc::Rc::new(multipart_partials(&app.views)),
            partial_extras: std::rc::Rc::new(partial_extras_map(app)),
            request_context: std::rc::Rc::new(request_context_views(&app.views)),
            locals_keys: render_locals_keys(&app.views, &app.controllers, &app.library_classes, &app.models),
            ivar_records: std::rc::Rc::new(ivar_record_partials(
                &app.views,
                &app.controllers,
                &app.library_classes,
            )),
            reference_reads: std::rc::Rc::new(reference_reader_names(app)),
            model_classes: std::rc::Rc::new(
                app.models
                    .iter()
                    .filter(|m| {
                        !m.methods()
                            .any(|d| matches!(d.name.as_str(), "empty?" | "blank?" | "present?"))
                    })
                    .map(|m| m.name.0.as_str().to_string())
                    .collect(),
            ),
            reference_targets: std::rc::Rc::new(reference_target_names(app)),
            nested_record_classes: std::rc::Rc::new(nested_record_classes(app)),
            nilable_scalar_reads: std::rc::Rc::new(nilable_scalar_reader_names(app)),
            html_safe_methods: std::rc::Rc::new(HtmlSafeMarks::of(app)),
            model_singulars: std::rc::Rc::new(
                app.models
                    .iter()
                    .map(|m| app.model_param_key(m.name.0.as_str()))
                    .collect(),
            ),
            model_lineage: std::rc::Rc::new(model_lineage(app)),
            sti_route_stems: std::rc::Rc::new(crate::lower::tag_builder::sti_route_stems(app)),
            sti_named_by_row: std::rc::Rc::new(crate::lower::tag_builder::sti_named_by_row(app)),
            slug_models: std::rc::Rc::new(
                app.models
                    .iter()
                    .filter(|m| {
                        m.body.iter().any(|item| matches!(
                            item,
                            crate::dialect::ModelBodyItem::Method { method, .. }
                                if method.name.as_str() == "to_param"
                        ))
                    })
                    .map(|m| app.model_param_key(m.name.0.as_str()))
                    .collect(),
            ),
            bool_readers: std::rc::Rc::new(bool_reader_names(app)),
            int_readers: std::rc::Rc::new(int_reader_names(app)),
            scalar_columns: std::rc::Rc::new(scalar_column_names(app)),
            column_names: std::rc::Rc::new(column_names(app)),
            kept_empty_columns: std::rc::Rc::new(kept_empty_column_names(app)),
            time_columns: std::rc::Rc::new(time_column_names(app)),
            store_readers: std::rc::Rc::new(store_reader_names(app)),
            partial_form_bindings: partial_form_bindings(&app.views, &app.library_classes),
            i18n: std::rc::Rc::new(crate::i18n::FormI18n::of(app)),
            route_helper_names: std::rc::Rc::new(
                route_helpers.iter().map(|(n, _, _)| n.clone()).collect(),
            ),
            app_helper_names: std::rc::Rc::new(
                app.helper_method_index.keys().chain(&app.view_visible_controller_methods).map(|n| n.as_str().to_string()).collect(),
            ),
            view_context_helpers: std::rc::Rc::new(view_context_helpers(app)),
            custom_turbo_stream_actions: std::rc::Rc::new(
                crate::lower::turbo_stream_forms::custom_turbo_stream_actions(&app.library_classes),
            ),
            direct_route_helpers: std::rc::Rc::new(
                crate::lower::routes::direct_helper_names(app)
                    .into_iter()
                    .chain(app.generated_route_helpers.iter().flat_map(|m| [m.name.as_str().to_string(), m.name.as_str().replace("_path", "_url")]))
                    .collect(),
            ),
            route_helper_arity: std::rc::Rc::new(
                route_helpers.iter().map(|(n, req, _)| (n.clone(), *req)).collect(),
            ),
            route_helper_max_arity: std::rc::Rc::new(
                route_helpers.into_iter().map(|(n, _, max_pos)| (n, max_pos)).collect(),
            ),
            strict_locals: std::rc::Rc::new(strict_locals_by_key(&app.views, &app.library_classes)),
            template_locals_keys: action_template_locals_keys(&app.views, &app.controllers),
            yielding_partials: std::rc::Rc::new(yielding),
            collection_element_locals: std::rc::Rc::new(element_locals),
            form_wrappers: std::rc::Rc::new(form_wrapper_helpers(app)),
            builder_overrides: std::rc::Rc::new(crate::lower::view::form_builder_overrides(app)),
            hidden_autocomplete: app.hidden_field_autocomplete,
            nested_attributes: std::rc::Rc::new(crate::lower::view::nested_attribute_associations(app)),
            form_with_entry: false,
            dynamic_form_fields: app.native_object_extend,
            app_has_custom_any: app_has_custom_any(app),
            app_has_custom_none: app_has_custom_none(app),
            app_has_own_blank: app_has_own_blank(app),
            ground_blank_calls: false,
        }
    }

    /// Ground `presence` / `present?` / `blank?` in the arguments of the
    /// helpers that write their markup inline as `ActiveSupport.presence(x)`.
    /// The Ruby family's emitter asks for it: only its runtime ships the predicates.
    pub fn ground_blank_calls(mut self) -> Self {
        self.ground_blank_calls = true;
        self
    }

    /// Open each template `form_with` site with the
    /// `ActionView::Base.new.form_with` entry. Only the Ruby family
    /// ships `ActionView::Base` (`runtime/ruby/action_view/base.rb`):
    /// the call exists so a mocha spy on the view context observes the
    /// site, and the strict targets have neither the class nor mocha.
    pub fn observe_form_with_entry(mut self) -> Self {
        self.form_with_entry = true;
        self
    }

    pub fn with_dynamic_form_fields(mut self, on: bool) -> Self {
        self.dynamic_form_fields = on;
        self
    }

    pub fn lower(&self, view: &View) -> LibraryClass {
        plain_text(view, &self.html_safe_methods, build_library_class(view, self, /*type_body=*/ true))
    }

    pub(crate) fn lower_untyped(&self, view: &View) -> LibraryClass {
        plain_text(view, &self.html_safe_methods, build_library_class(view, self, /*type_body=*/ false))
    }
}

/// A text/plain template (`.text.erb`, `.txt.erb`) writes `<%= x %>` as
/// it is: Rails' ERB handler escapes every other format but this one
/// (`escape_ignore_list`), so the walker's `html_escape` comes back off.
fn plain_text(view: &View, marks: &HtmlSafeMarks, mut lc: LibraryClass) -> LibraryClass {
    if !matches!(view.format.as_str(), "text" | "txt") {
        return lc;
    }
    fn unescape(e: &mut Expr, marks: &HtmlSafeMarks) {
        e.node.for_each_child_mut(&mut |c| unescape(c, marks));
        if let ExprNode::Send { recv: Some(_), method, .. } = &mut *e.node
            && let Some(own) = super::markup_text::of_twin(method.as_str())
            && marks.twins.iter().any(|(_, m, _)| m == own)
        {
            *method = Symbol::from(own);
            return;
        }
        let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node else { return };
        let helpers = matches!(&*recv.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["ActionView", "ViewHelpers"]));
        if helpers && method.as_str() == "truncate_safe" {
            let mut cut = view_helpers_call("truncate", args.clone());
            cut.span = e.span;
            cut.ty = Some(crate::ty::Ty::Str);
            *e = cut;
            return;
        }
        if !helpers || method.as_str() != "html_escape" || args.len() != 1 {
            return;
        }
        let arg = args[0].clone();
        let span = e.span;
        let already_string = matches!(&*arg.node, ExprNode::Send { method, args, .. } if method.as_str() == "to_s" && args.is_empty())
            || matches!(arg.ty, Some(crate::ty::Ty::Str));
        *e = if already_string {
            arg
        } else {
            let mut s = Expr::new(span, ExprNode::Send { recv: Some(arg), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false });
            s.ty = Some(crate::ty::Ty::Str);
            s
        };
    }
    for m in lc.methods_mut() {
        unescape(&mut m.body, marks);
    }
    lc
}

pub fn lower_view_to_library_class(view: &View, app: &App) -> LibraryClass {
    ViewLowerCtx::new(app).lower(view)
}

fn build_library_class(view: &View, lx: &ViewLowerCtx, type_body: bool) -> LibraryClass {
    let app = lx.app;
    let (dir, base) = split_view_name(view.name.as_str());
    let view_key = view_key_of(view, &lx.partial_stems);
    // A top-level template has no graph key, so the stem is asked for
    // directly.
    let stem = match base.starts_with('_') {
        true => lx.partial_stems.stem(&camelize_path(&snake_case(dir)), base),
        false => base.to_string(),
    };

    let module_id = view_module_id(dir);
    let method_name =
        crate::lower::view::view_method_name_for(&stem, view.format.as_str());

    let known_models: &[String] = &lx.known_models;
    // Rails binds a collection element to the local named after the
    // PARTIAL (or `as:`), not after its DIRECTORY: `render partial:
    // "rooms/opens/user", collection: users` hands the partial a `user`,
    // where the dir convention says `open`. The two agree for
    // `articles/_article` and part ways for a partial not named after its
    // directory — and the CALL side already binds the caller's name
    // (`emit_partial_each`'s `as_name.unwrap_or(base_name)`), so this half
    // was the one out of step: `_user`'s body read `user`, which resolved
    // to the module's own `user` method and recursed.
    //
    // Taken from the CALL SITES (`collection_element_locals`), not guessed
    // from the body: a body-reads-the-stem heuristic also fires on a
    // BLOCK parameter, which is how `rooms/layouts/_form` — whose
    // `form_with … do |form|` binds `form` — briefly lost its `yield` arg.
    //
    // The arg is a positional param, so a reserved-word `as:` (`as:
    // :for`) goes through `safe_local`, as its reads do.
    let arg_name =
        effective_record_arg(view, &lx.collection_element_locals, known_models, &lx.partial_stems);

    // Rewrite `@ivar` → bare `ivar` everywhere so the inferred arg name
    // (and any extra params we surface) read as plain locals in the
    // emitted body. Mirrors the controller-side ivar-to-local pass.
    // `ivar_locals` names each ivar's local once for the whole view, so
    // the params below and these reads agree (#753).
    let closure_raw: Vec<Symbol> = view_key
        .as_ref()
        .and_then(|k| lx.closures.get(k).cloned())
        .unwrap_or_default();
    let keys = view_key.as_ref().and_then(|k| lx.locals_keys.get(k));
    let apart = view_key
        .as_ref()
        .map(|k| locals_apart_from_ivars(view, k, &arg_name, &lx.ivar_records, keys.map(Vec::as_slice)))
        .unwrap_or_default();
    let ivar_locals = view_ivar_locals(view, &closure_raw, &apart);
    // Flash rename → ivar rewrite → extras collect, one pipeline shared
    // with the call-site contracts (see `extra_params::rewritten_extras`).
    let (rewritten, extra_params) =
        rewritten_extras(view, &ivar_locals, &arg_name, keys.map(Vec::as_slice), lx.request_context.contains(view.name.as_str()));

    // Rewrite `defined?(name)` marker Sends to `!name.nil?` checks.
    // Runs AFTER collect_extra_params so the inner Var name has been
    // captured as a nullable partial parameter. Once the partial's
    // signature includes `name: nil`, the nil-check captures the
    // same semantics the author intended ("is this optional local
    // present?") and downstream emitters don't need target-specific
    // `defined?` knowledge.
    let mut rewritten = rewritten;
    // An app override owns pluralize, content_tag, simple_format or a
    // turbo_refresh_*_tag,
    // including nested ERB calls. Qualify it before the framework
    // classifier consumes bare Sends. A controller's `helper_method` of
    // one of these names that isn't served by its own class-side clone is
    // refused instead (`analyze::diagnostics::controller_shadowed_view_helpers`).
    for helper in ["pluralize", "content_tag", "simple_format", "turbo_refresh_method_tag", "turbo_refresh_scroll_tag"] {
        let Some(owner) = app.helper_method_index.get(&Symbol::from(helper)) else { continue };
        fn qualify_helper(e: &mut Expr, helper: &str, owner: &ClassId) {
            e.node.for_each_child_mut(&mut |c| qualify_helper(c, helper, owner));
            if let ExprNode::Send { recv, method, .. } = &mut *e.node {
                if recv.is_none() && method.as_str() == helper {
                    *recv = Some(Expr::new(e.span, ExprNode::Const {
                        path: owner.0.as_str().split("::").map(Symbol::from).collect(),
                    }));
                }
            }
        }
        qualify_helper(&mut rewritten, helper, owner);
    }
    rewrite_defined_to_nil_check(&mut rewritten);
    // `local_assigns[:x]` → the bare local `x` runs after `template_locals`
    // allocates unique parameter names so colliding keys (e.g. `class` vs
    // `class_`, or `@title` vs `local_assigns[:title]`) map to distinct params.
    let keyword_locals: Vec<&str> = view
        .strict_locals
        .iter()
        .flat_map(|sl| sl.iter().skip(1))
        .map(|p| p.name.as_str())
        .collect();

    // The inferred record arg (e.g. `articles`, `article`) is the
    // required positional. Free locals discovered downstream
    // (`notice`, `alert`, …) get a `nil` default so controllers that
    // don't have a flash to pass can still call `Views::X.action(rec)`
    // without arity errors. Spinel-blog's hand-written views use
    // keyword-with-default for these (`notice: nil`); the lowerer
    // models the same callability with positional-with-nil-default
    // until kw-args are first-class in `Param`.
    let nil_default = Expr::new(
        view.body.span,
        ExprNode::Lit { value: Literal::Nil },
    );
    // View↔controller data contract. Partials and layouts take a single
    // record/body arg supplied by the render/yield call site (a local, not
    // an ivar), so they keep the convention-derived `arg_name`. ACTION
    // views (index/show/…) instead take exactly the @ivars their template
    // reads, in first-seen order — the controller passes `@<name>` for each
    // (see controller_to_library's render rewrite). A multi-ivar view like
    // home/index then receives all of @stories/@page/@show_more/…; a view
    // that reads exactly its one resource ivar (the blog) gets the same
    // signature the convention would have produced.
    let is_partial = base.starts_with('_');
    let is_layout = is_layout_dir(dir, is_partial);
    let is_action_view = !is_partial && !is_layout && !dir.is_empty();
    // A layout, or a partial that yields and never reads its record local,
    // takes the yielded markup in its record slot (`render "x" do … end`,
    // `render layout: "x" do … end`), a String. A partial under `layouts/`
    // is a partial: a strict-locals `layouts/_card` takes its declared
    // local there, which its `yield` must not append unescaped.
    let body_arg = (is_layout && !is_partial)
        || (is_partial && view_key_of(view, &lx.partial_stems).is_some_and(|k| lx.yielding_partials.contains(&k)));

    // Render-tree ivar closure: the ivars this view needs (its own reads ∪
    // the ivars every partial it renders needs, transitively). Action views
    // take exactly these as positional params; partials take their record
    // arg PLUS these (threaded from the rendering view); the controller /
    // render call sites pass the matching values. Layouts are body-only
    // for now (their call site is main.rb, not yet threaded).
    let closures = lx.closures.clone();
    let dyn_pools = lx.dyn_pools.clone();
    // `ivar_locals`: closure maps carry RAW ivar names (controller call
    // sites emit `@for` from them); the view-local identifiers derived
    // here rename reserved words (`for` → `for_`, or `for__` beside a
    // `@for_`), position-for-position with the raw list so caller arg
    // order still matches.
    let closure_ivars: Vec<String> =
        closure_raw.iter().map(|s| ivar_local(&ivar_locals, s.as_str())).collect();
    // A param's type is looked up by its ivar, not by its local name.
    let ivar_of = |local: &str| -> String {
        closure_raw
            .iter()
            .zip(&closure_ivars)
            .find(|(_, l)| l.as_str() == local)
            .map_or_else(|| local.to_string(), |(raw, _)| raw.as_str().to_string())
    };

    // A partial's locals are its interface: every `locals:` key any call
    // site passes becomes a trailing nil-default param (sorted; see
    // render_locals_keys). Names already on the signature as the record
    // or flash/defined? extras are skipped here. The record is a
    // `safe_local` name, so `locals: { class: }` is the `class_` record.
    let mut extra_params = extra_params;
    if is_partial {
        let keys_map = &lx.locals_keys;
        if let Some(keys) = view_key.as_ref().and_then(|k| keys_map.get(k).cloned()) {
            for k in keys {
                if crate::naming::safe_local(&k) != arg_name && !extra_params.contains(&k) {
                    extra_params.push(k);
                }
            }
        }
    }
    // Closure ivars are dropped after append by `drop_closure_names` (raw
    // key vs `safe_local` name) — for every view kind, not just partials.
    // An action view's or a layout's `typed` params already include its
    // closure ivars (above); a `defined?(@x)` marker or a `locals:` key
    // naming that same ivar must not also append it as a nil-default
    // extra, or the emitted method takes `x` twice — a duplicate
    // argument name, which is a Ruby syntax error (#389's sibling: that
    // one was partials only, this is every kind).
    drop_closure_names(&mut extra_params, &closure_ivars);

    // A bound form local is NOT interface (see `partial_form_bindings`):
    // render_locals_keys already filters the locals channel, and this
    // retain covers the OTHER extras channel — `defined?(f)` in the
    // partial body (stories/_form_errors guards a builder-dependent
    // hidden field with it) marks `f` as a defined?-extra in
    // collect_extra_params.
    let form_binding = (is_partial)
        .then(|| view_key.as_ref().and_then(|k| lx.partial_form_bindings.get(k)))
        .flatten();
    // A builder that overrides a stock field is the caller's object, which the partial takes.
    if let Some(binding) = form_binding.filter(|b| b.builder.is_none()) {
        extra_params.retain(|k| k != &binding.form_local);
    }
    if is_partial && view.strict_locals.is_none() {
        append_local_assigns_presence_extras(&mut extra_params, &view.body);
    }
    // An extra is a positional param, and a positional param cannot have
    // a reserved word as its name (`class`). `safe_local` renames it, the
    // same way `rewrite_local_assigns_to_locals` renames its reads. Call
    // sites pass extras by position, so they do not see the new name.
    let extra_params: Vec<String> =
        extra_params.iter().map(|k| crate::naming::safe_local(k)).collect();
    // The flash a partial this view renders reads (`ViewCtx::own_flash`).
    // A param a render hands a local by its slot's name holds that local
    // there (`local_key_of`), and a strict-locals partial takes no flash.
    let own_flash: [Option<String>; 2] = if is_partial && view.strict_locals.is_some() {
        Default::default()
    } else {
        flash_params(&extra_params).map(|param| {
            param
                .filter(|n| {
                    let key = local_key_of(&extra_params, n);
                    !keys.is_some_and(|keys| keys.iter().any(|k| k == key))
                })
                .map(str::to_string)
        })
    };

    // Typed primary params: (name, type, required). Extras (notice/alert/…)
    // are appended afterward as nullable optionals.
    let mut typed: Vec<(String, crate::ty::Ty)> = Vec::new();
    if is_action_view {
        for iv in &closure_ivars {
            typed.push((iv.clone(), closure_ivar_ty(view, &ivar_of(iv), &known_models, lx)));
        }
    } else {
        // Partial/layout: record/body arg from the render/yield call site,
        // then the threaded closure ivars. Layouts get the same closure
        // threading as partials — their call site is the Ruby emit path's
        // layout wrap (`apply_layout_lowering` rewrites each action's
        // `render(Views::X.y(...))` to pass the controller's @ivars), so a
        // layout reading @user/@title receives them like any partial. A
        // layout with an empty closure (the blog) keeps its body-only
        // signature, so the other targets' `Layouts.application(body)`
        // dispatch call sites are arity-stable.
        if !arg_name.is_empty() {
            // A partial under `layouts/` keeps its `String` slot whether or
            // not it carries the yield (`body_arg`), as before this change.
            typed.push((arg_name.clone(), partial_record_ty(lx.app, &view.name, &arg_name, dir, body_arg || is_layout, &known_models)));
        }
        for iv in &closure_ivars {
            // The record arg already covers a same-named ivar (a `_form`
            // whose record is `category` and which reads `@category`) —
            // don't emit a duplicate param. The call site excludes it too.
            if iv == &arg_name {
                continue;
            }
            typed.push((iv.clone(), closure_ivar_ty(view, &ivar_of(iv), &known_models, lx)));
        }
        // Layouts render in the controller's view context, where `flash`
        // is live — thread it as a param when the template reads it bare
        // (`flash[f]`). The layout wrap passes `@flash`.
        if is_layout && view_uses_bare_name(&rewritten, "flash") {
            typed.push(("flash".to_string(), crate::ty::Ty::Untyped));
        }
    }

    let mut params: Vec<Param> = Vec::new();
    for (n, _) in &typed {
        params.push(Param::positional(Symbol::from(n.as_str())));
    }
    // Non-partial, non-layout templates rendered with `locals: { ... }` (or
    // carrying `<%# locals: (...) %>`) receive every declared/passed local as
    // a trailing nil-defaulted untyped param right after the controller-supplied
    // `implicit_extras` (flash + action_name/controller_name/path_parameters),
    // matching `ViewArgs::locals` in `action_view_ivar_map`. Any unpassed extra
    // discovered only via `defined?`/`local_assigns` sits AFTER `template_locals`
    // so an omitted extra can never shift a supplied local.
    let mut implicit_extras: Vec<String> = Vec::new();
    let mut discovered_extras: Vec<String> = Vec::new();
    let mut template_local_pairs: Vec<(String, String)> = Vec::new();
    // (ident, optional presence-flag param ident for colliding non-strict flash/context locals)
    let mut template_local_params: Vec<(String, Option<String>)> = Vec::new();
    if !is_partial && !is_layout {
        let mod_name = if dir.is_empty() {
            String::new()
        } else {
            camelize_path(&snake_case(dir))
        };
        let view_stem = if view.format.as_str() == "html" {
            base.to_string()
        } else {
            format!("{base}_{}", view.format.as_str())
        };
        let raw_keys: Vec<String> = lx
            .template_locals_keys
            .get(&(mod_name, view_stem))
            .cloned()
            .unwrap_or_default();
        let raw_normalized: crate::det::HashSet<String> =
            raw_keys.iter().map(|k| valid_local_ident(k)).collect();
        let req_ctx = lx.request_context.contains(view.name.as_str());
        let has_implicit_action_name =
            req_ctx || view_uses_bare_name(&view.body, "action_name");
        let has_implicit_controller_name =
            req_ctx || view_uses_bare_name(&view.body, "controller_name");
        let has_implicit_path_parameters =
            req_ctx || view_uses_url_options_hash(&view.body);
        let flash_count = extra_params.len().min(2);
        for (i, n) in extra_params.into_iter().enumerate() {
            let is_implicit = i < flash_count
                || (n == "action_name" && has_implicit_action_name)
                || (n == "controller_name" && has_implicit_controller_name)
                || (n == "path_parameters" && has_implicit_path_parameters);
            if is_implicit {
                implicit_extras.push(n);
            } else if !raw_normalized.contains(&n) && !raw_keys.iter().any(|k| k == &n) {
                discovered_extras.push(n);
            }
        }
        let template_bound_locals = collect_view_local_bindings(&rewritten);
        let mut used_params: crate::det::HashSet<String> = typed
            .iter()
            .map(|(n, _)| n.clone())
            .chain(implicit_extras.iter().cloned())
            .chain(discovered_extras.iter().cloned())
            .collect();
        let strict_names: crate::det::HashSet<&str> = view
            .strict_locals
            .iter()
            .flatten()
            .map(|p| p.name.as_str())
            .collect();
        let template_la_presence = local_assigns_presence_keys(&view.body);
        for raw in &raw_keys {
            let mut ident = valid_local_ident(raw);
            while used_params.contains(&ident)
                || (ident != *raw
                    && (raw_keys.iter().any(|other| other == &ident)
                        || template_bound_locals.contains(&ident)))
            {
                ident.push('_');
            }
            used_params.insert(ident.clone());
            let implicit_slot: Option<&str> = match raw.as_str() {
                "notice" => implicit_extras.first().map(String::as_str),
                "alert" => implicit_extras.get(1).map(String::as_str),
                "action_name" | "controller_name" | "path_parameters" => implicit_extras
                    .iter()
                    .find(|n| n.as_str() == raw.as_str())
                    .map(String::as_str),
                _ => None,
            };
            let presence_ident = if (implicit_slot.is_some() && !strict_names.contains(raw.as_str()))
                || strict_local_default(view, raw).is_some()
                || template_la_presence.iter().any(|k| k == raw)
            {
                let mut pres = format!("__rh_has_{ident}");
                while used_params.contains(&pres)
                    || template_bound_locals.contains(&pres)
                    || raw_keys.iter().any(|other| other == &pres)
                {
                    pres.push('_');
                }
                used_params.insert(pres.clone());
                Some(pres)
            } else {
                None
            };
            template_local_pairs.push((raw.clone(), ident.clone()));
            template_local_params.push((ident, presence_ident));
        }
    } else {
        implicit_extras = extra_params;
    }
    let template_local_map: crate::det::HashMap<&str, &str> = template_local_pairs
        .iter()
        .map(|(raw, ident)| (raw.as_str(), ident.as_str()))
        .collect();
    // `<%# locals: (title: "Untitled") %>`, in the order declared: a default may read a local before it. Not the
    // parameter's own default: the controller passes every slot, and an explicit nil stays nil. Not after the rewrites
    // below: `local_assigns` keeps the value as passed, which they save from a body that assigns the local.
    if !is_partial && !is_layout {
        refused_template_defaults(view);
    }
    let mut defaults: Vec<Expr> = Vec::new();
    for declared in view.strict_locals.iter().flatten() {
        let raw = declared.name.as_str();
        let Some(default) = strict_local_default(view, raw) else { continue };
        let Some(at) = template_local_pairs.iter().position(|(r, _)| r == raw) else { continue };
        let (ident, Some(given)) = &template_local_params[at] else { continue };
        let var = |name: &str| Expr::new(default.span, ExprNode::Var { id: VarId(0), name: Symbol::from(name) });
        let value = default.clone();
        let chosen = ExprNode::If { cond: var(given), then_branch: var(ident), else_branch: value };
        defaults.push(Expr::new(
            default.span,
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: Symbol::from(ident.as_str()) },
                value: Expr::new(default.span, chosen),
            },
        ));
    }
    if !defaults.is_empty() {
        let body = std::mem::replace(&mut rewritten, nil_lit());
        let span = body.span;
        match *body.node {
            ExprNode::Seq { exprs } => defaults.extend(exprs),
            node => defaults.push(Expr { node: Box::new(node), ..body }),
        }
        rewritten = Expr::new(span, ExprNode::Seq { exprs: defaults });
    }
    let mut presence_map: crate::det::HashMap<&str, &str> = template_local_pairs
        .iter()
        .zip(template_local_params.iter())
        .filter_map(|((raw, _), (_, pres))| pres.as_deref().map(|p| (raw.as_str(), p)))
        .collect();
    for n in &implicit_extras {
        if let Some(target) = local_presence_target(n) {
            presence_map.insert(target, n.as_str());
        }
    }
    rewrite_local_assigns_to_locals_with_map(
        &mut rewritten,
        &keyword_locals,
        &template_local_map,
        &presence_map,
    );
    if !template_local_pairs.is_empty() {
        let strict_names: crate::det::HashSet<&str> = view
            .strict_locals
            .iter()
            .flatten()
            .map(|p| p.name.as_str())
            .collect();
        for ((raw, ident), (_, presence_ident)) in
            template_local_pairs.iter().zip(template_local_params.iter())
        {
            // Check whether this explicit local shares its raw name with an
            // implicit flash/context binding (`notice`, `alert`, `action_name`,
            // `controller_name`, `path_parameters`).
            let implicit_slot: Option<&str> = match raw.as_str() {
                "notice" => implicit_extras.first().map(String::as_str),
                "alert" => implicit_extras.get(1).map(String::as_str),
                "action_name" | "controller_name" | "path_parameters" => implicit_extras
                    .iter()
                    .find(|n| n.as_str() == raw.as_str())
                    .map(String::as_str),
                _ => None,
            };
            if let Some(implicit_name) = implicit_slot {
                let strict_only = strict_names.contains(raw.as_str());
                let fallback = if strict_only {
                    None
                } else {
                    presence_ident.as_deref().map(|p| (p, implicit_name))
                };
                rewrite_colliding_template_local_reads(
                    &mut rewritten,
                    implicit_name,
                    ident,
                    fallback,
                );
                if implicit_name != raw.as_str() {
                    rewrite_colliding_template_local_reads(
                        &mut rewritten,
                        raw,
                        ident,
                        fallback,
                    );
                }
            } else if ident != raw {
                // Local collided with an ivar param (`@title` -> `title`, while
                // explicit local `title` got `title_`): bare `title` sends
                // resolve to the explicit local while `@title` stays `Var("title")`.
                rewrite_colliding_template_local_reads(&mut rewritten, raw, ident, None);
            }
        }
    }
    let false_default = Expr::new(
        view.body.span,
        ExprNode::Lit { value: Literal::Bool { value: false } },
    );
    for n in &implicit_extras {
        let default = if local_presence_target(n).is_some() {
            false_default.clone()
        } else {
            nil_default.clone()
        };
        params.push(Param::with_default(
            Symbol::from(n.clone()),
            default,
        ));
    }
    for (ident, presence_ident) in &template_local_params {
        params.push(Param::with_default(
            Symbol::from(ident.clone()),
            nil_default.clone(),
        ));
        if let Some(pres) = presence_ident {
            params.push(Param::with_default(
                Symbol::from(pres.clone()),
                false_default.clone(),
            ));
        }
    }
    for n in &discovered_extras {
        params.push(Param::with_default(
            Symbol::from(n.clone()),
            nil_default.clone(),
        ));
    }

    // Method signature: typed param list so the body-typer (and per-target
    // type-aware dispatch) resolves `articles.empty?` to Array dispatch,
    // `article.title` to a model attribute, etc. Primaries typed above;
    // extras are nullable strings; template locals stay untyped since callers
    // may pass arbitrary value objects (e.g. a listing struct or String).
    let mut signature = build_view_signature_from(&typed, &implicit_extras);
    if !template_local_params.is_empty() || !discovered_extras.is_empty() {
        use crate::ty::{FnTy, Param as TyParam, ParamKind, Ty};
        let mut trailing_sig_params: Vec<TyParam> = Vec::new();
        for (ident, presence_ident) in &template_local_params {
            trailing_sig_params.push(TyParam {
                name: Symbol::from(ident.as_str()),
                ty: Ty::Untyped.into(),
                kind: ParamKind::Optional,
            });
            if let Some(pres) = presence_ident {
                trailing_sig_params.push(TyParam {
                    name: Symbol::from(pres.as_str()),
                    ty: Ty::Bool.into(),
                    kind: ParamKind::Optional,
                });
            }
        }
        let nilable_str = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
        for n in &discovered_extras {
            trailing_sig_params.push(TyParam {
                name: Symbol::from(n.as_str()),
                ty: nilable_str.clone().into(),
                kind: ParamKind::Optional,
            });
        }
        match &mut signature {
            Some(Ty::Fn(fn_ty)) => {
                let mut combined = fn_ty.params.to_vec();
                combined.extend(trailing_sig_params);
                fn_ty.params = combined.into();
            }
            _ => {
                signature = Some(Ty::Fn(Box::new(FnTy {
                    params: trailing_sig_params.into(),
                    block: None,
                    ret: std::sync::Arc::new(Ty::Str),
                    effects: crate::effect::EffectSet::default(),
                })));
            }
        }
    }

    let mut locals: Vec<String> = typed.iter().map(|(n, _)| n.clone()).collect();
    locals.extend(implicit_extras.iter().cloned());
    for (ident, presence_ident) in &template_local_params {
        locals.push(ident.clone());
        if let Some(pres) = presence_ident {
            locals.push(pres.clone());
        }
    }
    locals.extend(discovered_extras.iter().cloned());
    let mut ivar_params: Vec<String> =
        closure_ivars.iter().filter(|iv| is_action_view || **iv != arg_name).cloned().collect();

    // Not a local handed to it: a layout's `flash` is the controller's.
    if is_layout {
        ivar_params.push("flash".to_string());
    }

    // Nullable-for-predicates: the `nil`-default extras (notice/alert) PLUS
    // any Untyped param. `present?`/`blank?` are defined to handle nil
    // (Rails: `nil.present?` == false), so an Untyped ivar the controller
    // may leave nil (`@referer ||= request.referer`) must get the nil-safe
    // `!x.nil? && !x.empty?` form, not a bare `!x.empty?` that crashes on
    // nil. Blog-neutral: its present?/any? receivers are all Array-typed
    // collections or already-nullable — never bare Untyped params.
    let mut nullable: crate::det::HashSet<String> = implicit_extras
        .iter()
        .filter(|n| local_presence_target(n).is_none())
        .chain(template_local_params.iter().map(|(ident, _)| ident))
        .chain(discovered_extras.iter())
        .cloned()
        .collect();
    for (n, ty) in &typed {
        if matches!(ty, crate::ty::Ty::Untyped) {
            nullable.insert(n.clone());
        }
    }

    // The params that hold the rendering template's ivar of their name
    // (`ViewCtx::held_ivars`): the closure params, a partial's record
    // among them when it stands for its ivar (`ivar_record_partials`).
    let mut held_ivars: Vec<String> = closure_ivars
        .iter()
        .filter(|iv| is_action_view || **iv != arg_name || (is_partial && !apart.contains(&arg_name)))
        .cloned()
        .collect();

    // ── Strict-locals override ───────────────────────────────────────
    // A partial with a `<%# locals: (…) -%>` header declares its locals
    // interface EXACTLY. Its signature becomes: the FIRST declared local
    // as the POSITIONAL record (every render call site passes the record
    // positionally), then the ivar CLOSURE it reads (strict-locals
    // partials still access `@user`/`@showing_user` — Rails restricts
    // locals, not ivars — threaded from the caller like any partial),
    // then the remaining declared locals as KEYWORD params with header
    // defaults. Body refs to a declared local (`tag`, `comment`) resolve
    // as that param, not a same-named helper (`ApplicationHelper.tag`);
    // callers bind provided keyword locals by name, omitted ones default.
    // Not the declared form local of a bound partial: its `f.*` calls inline at compile time, and a caller has no builder to pass.
    let strict_without_form = view.strict_locals.as_ref().map(|sl| {
        let mut sl = sl
            .iter()
            .filter(|p| form_binding.is_none_or(|b| b.builder.is_some() || p.name.as_str() != b.form_local))
            .cloned()
            .collect::<Vec<Param>>();
        if sl.is_empty() && view.strict_kwrest.is_some() {
            sl.push(Param::with_default(Symbol::from(SYNTH_KWREST_REC), nil_lit()));
        }
        // The captured body a block render passes (`YIELD_BODY`), as the callers' contract has it.
        let takes_body = view_key
            .as_ref()
            .and_then(|k| lx.strict_locals.get(k))
            .is_some_and(|c| c.named.iter().any(|p| p.name.as_str() == YIELD_BODY));
        if takes_body && !sl.is_empty() && !sl.iter().any(|p| p.name.as_str() == YIELD_BODY) {
            sl.push(Param::keyword(Symbol::from(YIELD_BODY), Some(nil_lit())));
        }
        sl
    });
    if let Some(sl) = strict_without_form.as_ref().filter(|sl| is_partial && !sl.is_empty()) {
        use crate::ty::{FnTy, Param as TyParam, ParamKind, Ty};
        // The record is a positional param, so a reserved-word name
        // (`for:`) goes through `safe_local`, as its reads do. The
        // keyword locals keep their names: callers pass them by name.
        let mut record = sl[0].clone();
        record.name = Symbol::from(crate::naming::safe_local(record.name.as_str()));
        let record = &record;
        let record_name = record.name.as_str().to_string();
        let kw_locals = &sl[1..];
        // Closure ivars this partial reads, MINUS every declared local: a
        // name that's both a declared local and an `@ivar` read (`_threads`
        // declares `story:` and reads `@story`) collapses to one identifier
        // after the ivar→local rewrite, so the declared param covers it —
        // threading it again would emit a duplicate argument name.
        let declared: crate::det::HashSet<&str> = std::iter::once(record_name.as_str())
            .chain(kw_locals.iter().map(|p| p.name.as_str()))
            .chain(view.strict_kwrest.as_ref().map(|s| s.as_str()))
            .collect();
        let closure: Vec<String> = closure_ivars
            .iter()
            .filter(|iv| !declared.contains(iv.as_str()))
            .cloned()
            .collect();
        held_ivars = closure.clone();

        let mut new_params: Vec<Param> = Vec::new();
        let mut sig_params: Vec<TyParam> = Vec::new();
        new_params.push(match &record.default {
            Some(d) => Param::with_default(record.name.clone(), d.clone()),
            None => Param::positional(record.name.clone()),
        });
        sig_params.push(if sl[0].name.as_str() == SYNTH_KWREST_REC {
            TyParam {
                name: record.name.clone(),
                ty: Ty::Nil.into(),
                kind: ParamKind::Optional,
            }
        } else {
            TyParam {
                name: record.name.clone(),
                ty: if view.any_record { Ty::Untyped } else { declared_local_ty(view, sl[0].name.as_str(), &known_models, lx.app) }.into(),
                kind: ParamKind::Required,
            }
        });
        for iv in &closure {
            new_params.push(Param::positional(Symbol::from(iv.clone())));
            sig_params.push(TyParam {
                name: Symbol::from(iv.clone()),
                ty: closure_ivar_ty(view, &ivar_of(iv), &known_models, lx).into(),
                kind: ParamKind::Required,
            });
        }
        for p in kw_locals {
            new_params.push(p.clone());
            let is_bool_default = matches!(
                &p.default,
                Some(d) if matches!(&*d.node, ExprNode::Lit { value: Literal::Bool { .. } })
            );
            sig_params.push(TyParam {
                name: p.name.clone(),
                ty: if is_bool_default {
                    Ty::Bool.into()
                } else if p.name.as_str() == YIELD_BODY {
                    Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }.into()
                } else {
                    declared_local_ty(view, p.name.as_str(), &known_models, lx.app).into()
                },
                // These are Ruby KEYWORD params (`show_story: false`), not
                // positionals — strict targets (rust unpack_trailing_kwargs,
                // TS destructured-object def) need the Keyword kind to emit
                // and call them correctly.
                kind: ParamKind::Keyword { required: p.default.is_none() },
            });
        }
        // Keywords, not positional extras: a strict partial's callers bind by name, and an omitted one stays nil.
        if lx.request_context.contains(view.name.as_str()) {
            for name in ["action_name", "controller_name", "path_parameters"] {
                if declared.contains(name) {
                    continue;
                }
                new_params.push(Param::keyword(Symbol::from(name), Some(nil_lit())));
                let ty = if name == "path_parameters" {
                    Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) }
                } else {
                    Ty::Str
                };
                sig_params.push(TyParam {
                    name: Symbol::from(name),
                    ty: Ty::Union { variants: vec![ty, Ty::Nil].into() }.into(),
                    kind: ParamKind::Keyword { required: false },
                });
            }
        }
        // Trailing `**kwrest` MUST come last (after `kw_locals`, `YIELD_BODY`,
        // AND `request_context`), because a keyword param after `**` is a Ruby SyntaxError.
        if let Some(kwrest) = &view.strict_kwrest {
            new_params.push(Param {
                name: kwrest.clone(),
                default: None,
                keyword: true,
                rest: true,
                forwarding: false,
                from_keyword: false,
                from_kwrest: false,
            });
            sig_params.push(TyParam {
                name: kwrest.clone(),
                ty: Ty::Hash {
                    key: std::sync::Arc::new(Ty::Sym),
                    value: std::sync::Arc::new(Ty::Untyped),
                }
                .into(),
                kind: ParamKind::KeywordRest,
            });
        }
        params = new_params;
        // Nullable-for-predicates: nil-defaulted keyword locals PLUS any
        // Untyped record/closure param. Built BEFORE sig_params is moved
        // into the signature. Rebuilding (not extending the earlier set) is
        // correct because params were fully replaced — but it must still
        // cover the Untyped record/closure the caller may leave nil, or a
        // body predicate emits a bare `!x.empty?` that crashes on nil. A
        // bare `false`/`true` keyword default is a concrete Bool, not nil.
        nullable = kw_locals
            .iter()
            .filter(|p| {
                matches!(&p.default, Some(d)
                    if matches!(&*d.node, ExprNode::Lit { value: Literal::Nil }))
            })
            .map(|p| p.name.as_str().to_string())
            .collect();
        for tp in &sig_params {
            if matches!(*tp.ty, crate::ty::Ty::Untyped) {
                nullable.insert(tp.name.as_str().to_string());
            }
        }
        signature = Some(Ty::Fn(Box::new(FnTy {
            params: sig_params.into(),
            block: None,
            ret: std::sync::Arc::new(Ty::Str),
            effects: crate::effect::EffectSet::default(),
        })));
        locals = std::iter::once(record_name.clone())
            .chain(closure.iter().cloned())
            .chain(kw_locals.iter().map(|p| p.name.as_str().to_string()))
            .chain(
                ["action_name", "controller_name", "path_parameters"]
                    .into_iter()
                    .filter(|n| lx.request_context.contains(view.name.as_str()) && !declared.contains(n))
                    .map(str::to_string),
            )
            .chain(view.strict_kwrest.iter().map(|s| s.as_str().to_string()))
            .collect();
        ivar_params = closure;
    }

    let mut reserved_io = collect_view_local_bindings(&rewritten);
    if let Some(binding) = form_binding {
        reserved_io.insert(binding.form_local.clone());
    }
    let mut accumulator = "io".to_string();
    while locals.iter().any(|l| l == &accumulator) || reserved_io.contains(&accumulator) {
        accumulator = format!("_{accumulator}");
    }
    let (mut ivar_models, mut nilable_ivar_models) = view_ivar_models(app, &view.name, &ivar_locals);
    let mut record_classes: crate::det::HashMap<String, String> = app
        .view_ivar_types
        .get(&view.name)
        .into_iter()
        .chain(app.partial_local_types.get(&view.name))
        .flat_map(|types| types.iter())
        .filter_map(|(name, ty)| match ty.peel_nilable() {
            crate::ty::Ty::Class { id, .. } => {
                Some((name.as_str().to_owned(), id.0.as_str().to_owned()))
            }
            _ => None,
        })
        .collect();
    let mut str_ivars = view_str_ivars(app, &view.name);
    // Propagate top-level local aliases (`<% record = @request %>`) into
    // `ivar_models` / `record_classes` when assigned once from a known
    // model-typed ivar/local, so `form_with model: record` resolves the
    // record's real `param_key` instead of falling back to the view directory.
    // Also record single-assignment string/symbol locals (e.g.
    // `<% waiting = "backlog-wait-#{n}" %>`) in `str_ivars` so helpers like
    // `turbo_stream.replace(waiting, ...)` pass the string target directly
    // instead of wrapping it in `dom_id`.
    {
        let mut counts: crate::det::HashMap<String, usize> = crate::det::HashMap::default();
        fn count_assigns(e: &Expr, counts: &mut crate::det::HashMap<String, usize>) {
            if let ExprNode::Assign { target: LValue::Var { name, .. }, .. } = &*e.node {
                *counts.entry(name.as_str().to_string()).or_default() += 1;
            }
            e.node.for_each_child(&mut |c| count_assigns(c, counts));
        }
        count_assigns(&rewritten, &mut counts);
        let top_stmts: &[Expr] = match &*rewritten.node {
            ExprNode::Seq { exprs } => exprs.as_slice(),
            _ => std::slice::from_ref(&rewritten),
        };
        for stmt in top_stmts {
            if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*stmt.node
                && counts.get(name.as_str()) == Some(&1)
            {
                let is_str_value = matches!(
                    &*value.node,
                    ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } }
                        | ExprNode::StringInterp { .. }
                ) || matches!(
                    value.ty.as_ref().map(|t| t.peel_nilable()),
                    Some(crate::ty::Ty::Str | crate::ty::Ty::Sym)
                );
                if is_str_value {
                    str_ivars.insert(name.as_str().to_string());
                }
                if !ivar_models.contains_key(name.as_str()) {
                    let rhs_name = match &*value.node {
                        ExprNode::Var { name: rhs, .. } | ExprNode::Ivar { name: rhs } => Some(rhs.as_str()),
                        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                            Some(method.as_str())
                        }
                        _ => None,
                    };
                    if let Some(rhs) = rhs_name {
                        if str_ivars.contains(rhs) {
                            str_ivars.insert(name.as_str().to_string());
                        }
                        if let Some(model) = ivar_models.get(rhs).cloned() {
                            ivar_models.insert(name.as_str().to_string(), model);
                            if nilable_ivar_models.contains(rhs) {
                                nilable_ivar_models.insert(name.as_str().to_string());
                            }
                        }
                        if let Some(cls) = record_classes.get(rhs).cloned() {
                            record_classes.insert(name.as_str().to_string(), cls);
                        }
                    }
                }
            }
        }
    }
    // Not a name the caller gives: it may hold that before a capture is assigned to it.
    let captured_locals = self::walker::captured_locals(&rewritten, &lx.app_helper_names).into_iter().filter(|name| !locals.iter().any(|l| l == name.as_str())).collect::<Vec<_>>();
    let mut ctx = ViewCtx {
        in_kept_block: false,
        locals,
        ivar_params,
        assigned_locals: Vec::new(),
        captured_locals: captured_locals.into(),
        nested_assigned_locals: Vec::new(),
        // Only layouts consult arg_name (emit_yield → the `body` local);
        // action views don't yield, so an empty name is fine for them.
        arg_name: if is_action_view { String::new() } else { arg_name.clone() },
        resource_dir: dir.to_string(),
        synthetic_view_call: view.synthetic_view_call,
        lookup_prefixes: app.view_lookup_prefixes.get(&view.name).cloned().unwrap_or_default(),
        accumulator,
        form_records: Vec::new(),
        nullable_locals: nullable,
        reference_reads: lx.reference_reads.clone(),
        model_classes: lx.model_classes.clone(),
        reference_targets: lx.reference_targets.clone(),
        nested_record_classes: lx.nested_record_classes.clone(),
        nilable_scalar_reads: lx.nilable_scalar_reads.clone(),
        html_safe_methods: lx.html_safe_methods.clone(),
        model_singulars: lx.model_singulars.clone(),
        model_lineage: lx.model_lineage.clone(),
        slug_models: lx.slug_models.clone(),
        sti_route_stems: lx.sti_route_stems.clone(),
        sti_named_by_row: lx.sti_named_by_row.clone(),
        bool_readers: lx.bool_readers.clone(),
        int_readers: lx.int_readers.clone(),
        scalar_columns: lx.scalar_columns.clone(),
        column_names: lx.column_names.clone(),
        kept_empty_columns: lx.kept_empty_columns.clone(),
        time_columns: lx.time_columns.clone(),
        store_readers: lx.store_readers.clone(),
        route_helper_names: lx.route_helper_names.clone(),
        app_helper_names: lx.app_helper_names.clone(),
        view_context_helpers: lx.view_context_helpers.clone(),
        custom_turbo_stream_actions: lx.custom_turbo_stream_actions.clone(),
        direct_route_helpers: lx.direct_route_helpers.clone(),
        i18n: lx.i18n.clone(),
        route_helper_arity: lx.route_helper_arity.clone(),
        route_helper_max_arity: lx.route_helper_max_arity.clone(),
        form_wrappers: lx.form_wrappers.clone(),
        builder_overrides: lx.builder_overrides.clone(),
        hidden_autocomplete: lx.hidden_autocomplete,
        nested_attributes: lx.nested_attributes.clone(),
        form_with_entry: lx.form_with_entry,
        dynamic_form_fields: lx.dynamic_form_fields,
        app_has_custom_any: lx.app_has_custom_any,
        app_has_custom_none: lx.app_has_custom_none,
        app_has_own_blank: lx.app_has_own_blank,
        ground_blank_calls: lx.ground_blank_calls,
        model_param_keys: lx.model_param_keys.clone(),
        stylesheets: if app.asset_tables.app_sheets.is_empty() { app.stylesheets.clone() } else { app.asset_tables.app_sheets.clone() },
        every_stylesheet: app.every_stylesheet(),
        lexxy: app.gem_lock.as_ref().is_some_and(|lock| lock.has("lexxy")),
        lexxy_editor_adapter: app.gem_lock.as_ref().is_some_and(lexxy_uses_editor_adapter),
        partial_ivars: closures.clone(),
        partial_record_locals: lx.collection_element_locals.clone(),
        ivar_records: lx.ivar_records.clone(),
        formats: std::iter::once(view.format.as_str())
            .chain((view.format.as_str() != "html").then_some("html"))
            .map(str::to_string)
            .collect(),
        view_formats: lx.view_formats.clone(),
        dyn_pools: dyn_pools.clone(),
        partial_stems: lx.partial_stems.clone(),
        multipart_partials: lx.multipart_partials.clone(),
        partial_extras: lx.partial_extras.clone(),
        strict_locals: lx.strict_locals.clone(),
        yielding_partials: lx.yielding_partials.clone(),
        record_carries_yield: body_arg,
        view_name: crate::lower::view::fragment_template_path(view.name.as_str(), view.format.as_str()),
        ivar_models: std::rc::Rc::new(ivar_models),
        nilable_ivar_models: std::rc::Rc::new(nilable_ivar_models),
        record_classes: std::rc::Rc::new(record_classes),
        str_ivars: std::rc::Rc::new(str_ivars),
        ivar_locals: std::rc::Rc::new(ivar_locals),
        own_flash,
        held_ivars,
        non_model_locals: Vec::new(),
        temp_seq: std::rc::Rc::new(std::cell::Cell::new(0)),
    };

    if let Some(helper) = app.helper_views.get(&view.name) {
        return app_helpers::helper_class(helper, module_id, &ctx);
    }

    // Not left a bare call: past this lowering `flash` is the request's, and a route helper's name the route.
    let mut rewritten = rewritten;
    crate::lower::controller_to_library::util::map_expr_mut(&mut rewritten, &|e| {
        let ExprNode::Send { method, .. } = &*e.node else { return None };
        let name = method.as_str();
        if !(name == "flash" || name.ends_with("_path") || name.ends_with("_url")) || !ctx.reads_local(e) {
            return None;
        }
        let mut read = Expr::new(e.span, ExprNode::Var { id: VarId(0), name: method.clone() });
        read.ty = e.ty.clone();
        Some(read)
    });

    // A partial that receives a form builder as a local re-derives the
    // binding at compile time (`partial_form_bindings`): seed the
    // FormBuilderBinding so `f.*` calls inline exactly as in the
    // defining template, substitute `f.object` reads to the record
    // local, fold `defined?(f)` to true (the binding guarantees the
    // builder — every caller passes it), and prelude `f_method` (PATCH
    // for a persisted record, POST otherwise — same derivation the
    // inline form_with makes; `f.submit`'s default text branches on
    // it).
    let mut prelude: Vec<Expr> = Vec::new();
    let mut bound_form_info: Option<(String, String, Symbol, bool, String)> = None;
    if let Some(binding) = form_binding {
        let record_var = Symbol::from(binding.record_local.as_str());
        let form_method_var = Symbol::from("f_method");
        let model_name = binding
            .model_class
            .as_ref()
            .filter(|_| binding.name_local.is_none())
            .and_then(|class| ctx.model_param_keys.get(class))
            .cloned()
            .unwrap_or_else(|| binding.model_name.clone());
        if binding.builder.is_none() {
            bound_form_info = Some((
                binding.form_local.clone(),
                model_name.clone(),
                record_var.clone(),
                binding.recordless,
                binding.id_prefix.clone(),
            ));
        }
        let overridden = binding.builder.as_ref().and_then(|b| ctx.builder_overrides.get(b)).cloned().unwrap_or_default();
        rewritten = self::form_with::rewrite_form_object_reads(
            &rewritten,
            &binding.form_local,
            &record_var,
            &model_name,
        );
        if !overridden.contains("field_id") {
            rewritten = self::form_with::rewrite_form_field_id_reads(
                &rewritten,
                &binding.form_local,
                &binding.id_prefix,
                None,
                &model_name,
                ctx.dynamic_form_fields,
            );
        }
        rewritten = self::form_with::rewrite_form_index_reads(
            &rewritten,
            &binding.form_local,
            &Expr::new(Span::synthetic(), match &binding.index_local {
                Some(name) => ExprNode::Var { id: VarId(0), name: Symbol::from(name.as_str()) },
                None => ExprNode::Lit { value: Literal::Nil },
            }),
        );
        for p in &mut params {
            if let Some(default) = &mut p.default {
                *default = self::form_with::rewrite_form_object_reads(
                    default,
                    &binding.form_local,
                    &record_var,
                    &model_name,
                );
                if !overridden.contains("field_id") {
                    *default = self::form_with::rewrite_form_field_id_reads(
                        default,
                        &binding.form_local,
                        &binding.id_prefix,
                        None,
                        &model_name,
                        ctx.dynamic_form_fields,
                    );
                }
                *default = self::form_with::rewrite_form_index_reads(
                    default,
                    &binding.form_local,
                    &Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
                );
            }
        }
        rewritten = fold_defined_form_local(&rewritten, &binding.form_local);
        let builder = (!overridden.is_empty()).then(|| binding.builder.as_ref().map(|b| {
            Expr::new(Span::synthetic(), ExprNode::Const { path: b.split("::").map(Symbol::from).collect() })
        })).flatten();
        ctx.form_records.push(FormBuilderBinding {
            form_param: binding.form_local.clone(),
            model_name,
            model_class: ctx.record_classes.get(&binding.record_local).cloned()
                .or_else(|| ctx.i18n.model_class(&binding.model_name).map(str::to_owned))
                .or_else(|| binding.name_local.is_some().then(|| binding.model_class.clone()).flatten()),
            record_var: record_var.clone(),
            form_method_var: form_method_var.clone(),
            id_prefix: binding.id_prefix.clone(),
            id_prefix_expr: None,
            recordless: binding.recordless,
            may_be_falsy: false,
            overridden: overridden.clone(),
            builder: builder.clone(),
            child_counters: Default::default(),
        });

        let form_method_value = if binding.recordless {
            lit_sym(Symbol::from("post"))
        } else {
            let record_ref = Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: VarId(0), name: record_var },
            );
            let persisted = send(
                Some(record_ref),
                "persisted?",
                Vec::new(),
                None,
                false,
            );
            Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: persisted,
                    then_branch: lit_sym(Symbol::from("patch")),
                    else_branch: lit_sym(Symbol::from("post")),
                },
            )
        };
        prelude.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: form_method_var },
                value: form_method_value,
            },
        ));
    }

    let mut body_stmts: Vec<Expr> = Vec::new();
    body_stmts.push(assign_accumulator_string_new(&ctx.accumulator));
    // The runtime's hidden inputs (the CSRF token, `_method`, `button_to`'s) follow the app, as the inline ones below do.
    if ctx.hidden_autocomplete {
        body_stmts.push(accumulator_append_call(view_helpers_call("keep_hidden_autocomplete", Vec::new()), &ctx));
    }
    body_stmts.extend(prelude);
    stamp_view_string_locals(&mut rewritten, &ctx.locals);
    let walked_stmts = walk_counting(&rewritten, &ctx);
    // If a stock bound form partial still forwards its builder local (`f`) to
    // an unbound child partial or helper, materialize a matching FormBuilder
    // instance so the local resolves instead of raising NameError. Custom
    // builders already receive the caller's builder parameter and are left intact.
    if let Some((form_local, model_name, record_var, recordless, id_prefix)) = bound_form_info
        && walked_stmts.iter().any(|s| self::form_with::expr_references_form_param(s, &form_local))
    {
        let builder_const = Expr::new(
            Span::synthetic(),
            ExprNode::Const {
                path: vec![
                    Symbol::from("ActionView"),
                    Symbol::from("Helpers"),
                    Symbol::from("FormBuilder"),
                ],
            },
        );
        let record_arg = if recordless {
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
        } else {
            var_ref(record_var)
        };
        let template_arg = send(
            Some(Expr::new(
                Span::synthetic(),
                ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("Base")] },
            )),
            "new",
            Vec::new(),
            None,
            true,
        );
        let mut opt_entries: Vec<(Expr, Expr)> = Vec::new();
        if !id_prefix.is_empty() {
            opt_entries.push((lit_sym(Symbol::from("namespace")), lit_str(id_prefix)));
        }
        opt_entries.push((
            lit_sym(Symbol::from("allow_method_names_outside_object")),
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
        ));
        let options_arg = Expr::new(Span::synthetic(), ExprNode::Hash { entries: opt_entries, kwargs: false });
        body_stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: Symbol::from(form_local.as_str()) },
                value: send(
                    Some(builder_const),
                    "new",
                    vec![lit_str(model_name), record_arg, template_arg, options_arg],
                    None,
                    true,
                ),
            },
        ));
    }
    body_stmts.extend(walked_stmts);
    body_stmts.iter_mut().for_each(self::walker::escape_slots_once);
    body_stmts.push(accumulator_result_ref(&ctx.accumulator));
    if let Some((binding, name)) = form_binding.and_then(|b| b.name_local.as_ref().map(|n| (b, n))) {
        let var = |name: &str| Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(name) });
        let id = format!("rh_{}_id", binding.form_local);
        let attr = format!("rh_{}_name", binding.form_local);
        for stmt in &mut body_stmts {
            form_builder::mark_text(stmt, form_builder::BUILDER_NAME_MARK, &var(name), &var(&attr));
            form_builder::mark_text(stmt, form_builder::BUILDER_ID_MARK, &var(&id), &var(&id));
        }
        for (local, helper) in [(&attr, "html_escape"), (&id, "object_name_id")] {
            let given = send(Some(var(name)), "to_s", Vec::new(), None, false);
            body_stmts.insert(1, Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Var { id: VarId(0), name: Symbol::from(local.as_str()) },
                    value: view_helpers_call(helper, vec![given]),
                },
            ));
        }
    }

    let mut body = seq(body_stmts);
    // File-grain catch-all: whatever synthesis the walk-level stamps
    // didn't reach (`io = String.new`, the trailing `io`, TODO
    // markers from unrecognized shapes) attributes to the template as
    // a whole, so an emit-time diagnostic always names the right file.
    body.inherit_span(view.body.span);

    // View methods render HTML — they're functions in the spinel
    // sense (return String), so Method is the right kind.
    let mut method = MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: method_name,
        receiver: MethodReceiver::Class,
        params,
        body,
        signature,
        effects: EffectSet::default(),
        enclosing_class: Some(module_id.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    };

    // Lower expression-position `tag.<el>(...)` calls that survived the
    // ERB walk (e.g. `locals: { head: tag.label(...) }` or `link_to
    // tag.span(...), path`). Runs before typing and Ruby helper/route
    // qualification so expressions inside the tag builder get both.
    // Only a genuine view local named `tag` shadows Rails' tag builder;
    // an ivar parameter lowered from `@tag` does not.
    let local_shadows_tag = (ctx.locals.iter().any(|l| l == "tag")
        && !ctx.ivar_params.iter().any(|l| l == "tag"))
        || ctx.assigned_locals.iter().any(|l| l == "tag");
    crate::lower::tag_builder::lower_view_tag_builders_in_method(
        &mut method,
        app,
        local_shadows_tag,
        lx.form_with_entry,
    );

    // Run the body-typer over the lowered body so per-target emitters
    // get typed Sends (e.g. `articles.empty?` with recv typed as
    // `Ty::Array<Article>` so the Array dispatch resolves correctly).
    // Single-view path uses an empty class registry (sufficient for
    // primitive Array/String/Hash dispatch); the bulk entry above
    // re-types with the merged registry for cross-class resolution.
    if type_body {
        type_method_body(&mut method);
    }

    view_module(module_id, method)
}

fn view_module(name: ClassId, method: MethodDef) -> LibraryClass {
    LibraryClass {
        is_module: true,
        ..LibraryClass::new(name)
    }.with_methods(vec![method])
}

/// Stamp `Ty::Str` on reads of view-local variables whose every assignment in
/// the template comes from a String-producing form (`yield`, `capture`,
/// `content_for(:slot)`, `raw(...)`, or String literals/interpolations).
/// `predicates::rewrite_predicates` uses this to lower `decision.present?` /
/// `decision.blank?` through `ActiveSupport.present?` / `ActiveSupport.blank?`
/// so whitespace-only captured layout blocks (`"\n  \n"`) evaluate as blank.
fn stamp_view_string_locals(body: &mut Expr, param_locals: &[String]) {
    use crate::det::HashSet;
    use crate::expr::LValue;

    fn is_nil_or_empty(e: &Expr) -> bool {
        matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
            || matches!(&*e.node, ExprNode::Seq { exprs } if exprs.is_empty())
    }

    fn is_string_source(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Yield { .. }
            | ExprNode::Lit { value: Literal::Str { .. } }
            | ExprNode::StringInterp { .. } => true,
            ExprNode::Send { recv: None, method, block: Some(_), .. }
                if method.as_str() == "capture" =>
            {
                true
            }
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if matches!(method.as_str(), "content_for" | "raw") && args.len() == 1 =>
            {
                true
            }
            ExprNode::If { then_branch, else_branch, .. } => {
                (is_string_source(then_branch) || is_nil_or_empty(then_branch))
                    && (is_string_source(else_branch) || is_nil_or_empty(else_branch))
            }
            ExprNode::Seq { exprs } => exprs.last().is_some_and(is_string_source),
            _ => false,
        }
    }

    fn push_lambda_shadowed(
        params: &[Symbol],
        rest_param: &Option<Symbol>,
        extra_params: &[crate::dialect::Param],
        block_param: &Option<Symbol>,
        block_locals: &[Symbol],
        shadowed: &mut Vec<String>,
    ) {
        shadowed.extend(params.iter().map(|s| s.as_str().to_string()));
        if let Some(r) = rest_param {
            shadowed.push(r.as_str().to_string());
        }
        shadowed.extend(extra_params.iter().map(|p| p.name.as_str().to_string()));
        if let Some(b) = block_param {
            shadowed.push(b.as_str().to_string());
        }
        shadowed.extend(block_locals.iter().map(|s| s.as_str().to_string()));
    }

    fn collect(
        e: &Expr,
        shadowed: &mut Vec<String>,
        assigned_string: &mut HashSet<String>,
        tainted: &mut HashSet<String>,
    ) {
        match &*e.node {
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
                let prev = shadowed.len();
                push_lambda_shadowed(params, rest_param, extra_params, block_param, block_locals, shadowed);
                for p in extra_params {
                    if let Some(d) = &p.default {
                        collect(d, shadowed, assigned_string, tainted);
                    }
                }
                collect(body, shadowed, assigned_string, tainted);
                shadowed.truncate(prev);
                return;
            }
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                let s = name.as_str();
                if !shadowed.iter().any(|x| x == s) {
                    if is_string_source(value) {
                        assigned_string.insert(s.to_string());
                    } else {
                        tainted.insert(s.to_string());
                    }
                }
            }
            ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
                let s = name.as_str();
                if !shadowed.iter().any(|x| x == s) {
                    tainted.insert(s.to_string());
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Var { name, .. } = t {
                        let s = name.as_str();
                        if !shadowed.iter().any(|x| x == s) {
                            tainted.insert(s.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| collect(c, shadowed, assigned_string, tainted));
    }

    fn stamp(e: &mut Expr, string_locals: &HashSet<String>, shadowed: &mut Vec<String>) {
        match &mut *e.node {
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
                let prev = shadowed.len();
                push_lambda_shadowed(params, rest_param, extra_params, block_param, block_locals, shadowed);
                for p in extra_params.iter_mut() {
                    if let Some(d) = &mut p.default {
                        stamp(d, string_locals, shadowed);
                    }
                }
                stamp(body, string_locals, shadowed);
                shadowed.truncate(prev);
                return;
            }
            ExprNode::Var { name, .. } => {
                if e.ty.is_none()
                    && string_locals.contains(name.as_str())
                    && !shadowed.iter().any(|x| x == name.as_str())
                {
                    e.ty = Some(crate::ty::Ty::Str);
                }
                return;
            }
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                if e.ty.is_none()
                    && string_locals.contains(method.as_str())
                    && !shadowed.iter().any(|x| x == method.as_str())
                {
                    e.ty = Some(crate::ty::Ty::Str);
                }
                return;
            }
            _ => {}
        }
        e.node.for_each_child_mut(&mut |c| stamp(c, string_locals, shadowed));
    }

    let mut assigned_string = HashSet::default();
    let mut tainted: HashSet<String> = param_locals.iter().cloned().collect();
    let mut shadowed = Vec::new();
    collect(body, &mut shadowed, &mut assigned_string, &mut tainted);
    let string_locals: HashSet<String> = assigned_string
        .into_iter()
        .filter(|name| !tainted.contains(name))
        .collect();
    if !string_locals.is_empty() {
        shadowed.clear();
        stamp(body, &string_locals, &mut shadowed);
    }
}

/// Params — the narrowing-accessor contract over `Roundhouse::
/// ParamValue` (`runtime/ruby/params.rb`). Registered for the app
/// lowerer the same way `Db` is; the bodies are ordinary transpiled
/// Ruby, so this only has to teach the app-side typer the signatures.
pub fn insert_params_stub(
    classes: &mut crate::det::HashMap<ClassId, crate::analyze::ClassInfo>,
) {
    use crate::lower::typing::fn_sig;
    use crate::ty::Ty;

    let param_value = Ty::Class {
        id: ClassId(Symbol::from("Roundhouse::ParamValue")),
        args: vec![].into(),
    };
    let hash = Ty::Hash {
        key: std::sync::Arc::new(Ty::Str),
        value: std::sync::Arc::new(param_value),
    };
    let mut info = crate::analyze::ClassInfo::default();
    info.class_methods.insert(
        Symbol::from("sub"),
        fn_sig(
            vec![(Symbol::from("params"), hash.clone()), (Symbol::from("key"), Ty::Str)],
            hash.clone(),
        ),
    );
    info.class_methods.insert(
        Symbol::from("str"),
        fn_sig(
            vec![
                (Symbol::from("sub"), hash.clone()),
                (Symbol::from("key"), Ty::Str),
                (Symbol::from("fallback"), Ty::Str),
            ],
            Ty::Str,
        ),
    );
    info.class_methods.insert(
        Symbol::from("provided"),
        fn_sig(
            vec![(Symbol::from("sub"), hash.clone()), (Symbol::from("key"), Ty::Str)],
            Ty::Bool,
        ),
    );
    // The scalar readers `from_raw` calls and the multiparameter record
    // it keeps — Rails' cast on the Ruby family, pass-throughs on the
    // other targets (each target's `params` runtime).
    let strs = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    info.class_methods.insert(
        Symbol::from("scalar_provided"),
        fn_sig(vec![(Symbol::from("sub"), hash.clone()), (Symbol::from("key"), Ty::Str)], Ty::Bool),
    );
    info.class_methods.insert(
        Symbol::from("scalar"),
        fn_sig(vec![(Symbol::from("sub"), hash.clone()), (Symbol::from("key"), Ty::Str)], Ty::Str),
    );
    info.class_methods.insert(Symbol::from("no_fields"), fn_sig(vec![], strs.clone()));
    info.class_methods.insert(
        Symbol::from("multiparameter_fields"),
        fn_sig(vec![(Symbol::from("sub"), hash.clone()), (Symbol::from("keys"), strs.clone())], strs.clone()),
    );
    info.class_methods.insert(
        Symbol::from("multiparameter_unsupported"),
        fn_sig(vec![(Symbol::from("sub"), hash), (Symbol::from("keys"), strs.clone())], Ty::Bool),
    );
    info.class_methods.insert(
        Symbol::from("any_of"),
        fn_sig(vec![(Symbol::from("list"), strs.clone()), (Symbol::from("names"), strs)], Ty::Bool),
    );
    for name in [
        "sub",
        "str",
        "provided",
        "scalar_provided",
        "scalar",
        "no_fields",
        "multiparameter_fields",
        "multiparameter_unsupported",
        "any_of",
    ] {
        info.class_method_kinds
            .insert(Symbol::from(name), crate::dialect::AccessorKind::Method);
    }
    classes.insert(ClassId(Symbol::from("Params")), info);
}

/// Db — the per-target primitive persistence shim's typing contract
/// (backend-agnostic: cruby-gem sqlite, spinel-FFI sqlite, future
/// siblings all satisfy it; stmt handle opaque-as-Integer, per-target
/// narrowing at emit). Shared between the app-lowering registry
/// (`insert_framework_stubs`) and the runtime-transpile pre-seed
/// (`runtime_src::seed_well_known_classes`) — the raw-SQL connection
/// facade in runtime/ruby/active_record/connection.rb calls Db
/// directly, so the runtime body-typer needs the same contract.
pub fn insert_db_stub(
    classes: &mut crate::det::HashMap<ClassId, crate::analyze::ClassInfo>,
) {
    use crate::lower::typing::fn_sig;
    use crate::ty::{FnTy, Ty};

    // Db — primitive surface the per-model `_adapter_*` Level-3
    // emit calls into. Backend-agnostic (sqlite via cruby gem here,
    // spinel-FFI sqlite planned, postgres/etc. siblings later); every
    // shim satisfies this contract. Stmt handle is opaque (Integer
    // here); per-target narrowing happens at emit time. See
    // project_level_3_adapter_emit.md and runtime/ruby/db.rbs.
    let mut db_info = crate::analyze::ClassInfo::default();
    db_info.class_methods.insert(
        Symbol::from("configure"),
        fn_sig(vec![(Symbol::from("path"), Ty::Str)], Ty::Nil),
    );
    db_info.class_methods.insert(
        Symbol::from("close"),
        fn_sig(vec![], Ty::Nil),
    );
    db_info.class_methods.insert(
        Symbol::from("database_path"),
        fn_sig(vec![], Ty::Str),
    );
    // The adapter Rails reports ("sqlite3", "postgresql"): the runtime's
    // bulk writes pick the database's SQL spelling by it.
    db_info.class_methods.insert(
        Symbol::from("adapter_name"),
        fn_sig(vec![], Ty::Str),
    );
    // A connection handle's pool slot, and the pair its statements run
    // between (connection.rb).
    db_info.class_methods.insert(Symbol::from("connection_slot"), fn_sig(vec![(Symbol::from("base"), Ty::Bool)], Ty::Int));
    db_info.class_methods.insert(Symbol::from("enter_slot"), fn_sig(vec![(Symbol::from("slot"), Ty::Int), (Symbol::from("base"), Ty::Bool)], Ty::Nil));
    db_info.class_methods.insert(Symbol::from("hold_slot"), fn_sig(vec![(Symbol::from("slot"), Ty::Int), (Symbol::from("base"), Ty::Bool)], Ty::Nil));
    db_info.class_methods.insert(Symbol::from("leave_slot"), fn_sig(vec![], Ty::Nil));
    // A write that returns rows (`INSERT … RETURNING`): a statement
    // handle, read as `prepare`'s is.
    db_info.class_methods.insert(
        Symbol::from("exec_returning"),
        fn_sig(vec![(Symbol::from("sql"), Ty::Str)], Ty::Int),
    );
    let hash_config = ClassId(Symbol::from("ActiveRecord::DatabaseConfigurations::HashConfig"));
    let hash_config_methods = [
        ("database", Ty::Str),
        ("adapter", Ty::Str),
        ("name", Ty::Str),
        ("env_name", Ty::Str),
        ("schema_dump", Ty::Str),
        ("seeds?", Ty::Bool),
        ("database_tasks?", Ty::Bool),
    ];
    for id in [hash_config.clone(), ClassId(Symbol::from("HashConfig"))] {
        let info = classes.entry(id).or_default();
        for (name, ty) in &hash_config_methods {
            info.instance_methods.entry(Symbol::from(*name)).or_insert_with(|| ty.clone());
        }
    }
    // The per-request replay cache, which `ActiveRecord::Base.uncached`
    // (active_record/connection.rb, ruby family) suspends for a block.
    for (name, ret) in [
        ("query_cache_begin", Ty::Nil),
        ("query_cache_end", Ty::Nil),
        ("query_cache_enabled?", Ty::Bool),
    ] {
        db_info.class_methods.insert(Symbol::from(name), fn_sig(vec![], ret));
    }
    db_info.class_methods.insert(
        Symbol::from("exec"),
        fn_sig(vec![(Symbol::from("sql"), Ty::Str)], Ty::Nil),
    );
    db_info.class_methods.insert(
        Symbol::from("prepare"),
        fn_sig(vec![(Symbol::from("sql"), Ty::Str)], Ty::Int),
    );
    // A nullable text bind on a prepared statement (1-based), nil binding
    // NULL: `RawConnection#exec_params` binds each `$n` param this way
    // (#2168), as runtime/ruby/db.rbs declares it.
    db_info.class_methods.insert(
        Symbol::from("bind_text_opt"),
        fn_sig(
            vec![
                (Symbol::from("stmt"), Ty::Int),
                (Symbol::from("i"), Ty::Int),
                (Symbol::from("value"), Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
            ],
            Ty::Nil,
        ),
    );
    // `prepare` past the statement and query caches, for SQL the caller
    // wrote (`RawConnection#exec_params`, #2168), as runtime/ruby/db.rbs
    // declares it.
    db_info.class_methods.insert(
        Symbol::from("prepare_uncached"),
        fn_sig(vec![(Symbol::from("sql"), Ty::Str)], Ty::Int),
    );
    db_info.class_methods.insert(
        Symbol::from("step?"),
        fn_sig(vec![(Symbol::from("stmt"), Ty::Int)], Ty::Bool),
    );
    db_info.class_methods.insert(
        Symbol::from("column_int"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Int,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("column_text"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Str,
        ),
    );
    // Nullable-column reads: NULL comes back as nil, not the type's
    // zero. `ty_of_column_slot` types those columns the same way, so
    // the hydration assignment lines up.
    db_info.class_methods.insert(
        Symbol::from("column_int_opt"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("column_float_opt"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Union { variants: vec![Ty::Float, Ty::Nil].into() },
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("column_text_opt"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("column_bool_opt"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() },
        ),
    );
    // Nullable-column writes: nil renders the SQL keyword NULL.
    db_info.class_methods.insert(
        Symbol::from("escape_string_opt"),
        fn_sig(
            vec![(Symbol::from("s"), Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() })],
            Ty::Str,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("escape_int_opt"),
        fn_sig(
            vec![(Symbol::from("n"), Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() })],
            Ty::Str,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("escape_float_opt"),
        fn_sig(
            vec![(Symbol::from("f"), Ty::Union { variants: vec![Ty::Float, Ty::Nil].into() })],
            Ty::Str,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("escape_bool_opt"),
        fn_sig(
            vec![(Symbol::from("b"), Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() })],
            Ty::Str,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("finalize"),
        fn_sig(vec![(Symbol::from("stmt"), Ty::Int)], Ty::Nil),
    );
    db_info.class_methods.insert(
        Symbol::from("last_insert_rowid"),
        fn_sig(vec![], Ty::Int),
    );
    db_info.class_methods.insert(
        Symbol::from("changes"),
        fn_sig(vec![], Ty::Int),
    );
    db_info.class_methods.insert(
        Symbol::from("escape_string"),
        fn_sig(vec![(Symbol::from("s"), Ty::Str)], Ty::Str),
    );
    // `t.binary` columns: the same shapes as the text pair, a separate
    // name because a target without string encodings (Rust) cannot tell
    // bytes from text by the value.
    db_info.class_methods.insert(
        Symbol::from("escape_binary"),
        fn_sig(vec![(Symbol::from("s"), Ty::Str)], Ty::Str),
    );
    db_info.class_methods.insert(
        Symbol::from("escape_binary_opt"),
        fn_sig(
            vec![(Symbol::from("s"), Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() })],
            Ty::Str,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("column_binary"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Str,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("column_binary_opt"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("escape_int"),
        fn_sig(vec![(Symbol::from("n"), Ty::Int)], Ty::Str),
    );
    db_info.class_methods.insert(
        Symbol::from("column_count"),
        fn_sig(vec![(Symbol::from("stmt"), Ty::Int)], Ty::Int),
    );
    db_info.class_methods.insert(
        Symbol::from("column_name"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Str,
        ),
    );
    // Dynamic per-column read — Int/Float/Str/nil by column affinity;
    // Untyped is the honest contract for raw SQL.
    db_info.class_methods.insert(
        Symbol::from("column_value"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("i"), Ty::Int)],
            Ty::Untyped,
        ),
    );
    db_info.class_methods.insert(
        Symbol::from("column_bool"),
        fn_sig(
            vec![(Symbol::from("stmt"), Ty::Int), (Symbol::from("idx"), Ty::Int)],
            Ty::Bool,
        ),
    );
    // `ActiveRecord::Base.transaction`'s per-thread nesting depth
    // (connection.rb) — boxed behind this accessor instead of a raw
    // `Thread.current`/`Fiber[]` read so the body-typer resolves it
    // concretely, same as every other Db call here. See the contract
    // note in runtime/ruby/db.rbs.
    db_info.class_methods.insert(
        Symbol::from("_txn_depth"),
        fn_sig(vec![], Ty::Int),
    );
    db_info.class_methods.insert(
        Symbol::from("_txn_depth="),
        fn_sig(vec![(Symbol::from("value"), Ty::Int)], Ty::Int),
    );
    // Bit `depth - 1` records whether that frame can be joined. A
    // fixture transaction is not joinable, so a nested save or
    // destroy opens a savepoint (connection.rb). Same boxed accessor
    // as the depth so the body stays concretely typed.
    db_info.class_methods.insert(
        Symbol::from("_txn_joinable_bits"),
        fn_sig(vec![], Ty::Int),
    );
    db_info.class_methods.insert(
        Symbol::from("_txn_joinable_bits="),
        fn_sig(vec![(Symbol::from("value"), Ty::Int)], Ty::Int),
    );
    // Whether the connection holds a transaction — one ActiveRecord
    // opened or one opened beneath it (connection.rb's
    // `self.transaction` joins the latter instead of nesting a BEGIN).
    db_info.class_methods.insert(Symbol::from("transaction_open?"), fn_sig(vec![], Ty::Bool));
    // Whether this thread is being killed (connection.rb's `transaction`
    // rolls back rather than committing a block that never finished).
    db_info.class_methods.insert(Symbol::from("thread_aborting?"), fn_sig(vec![], Ty::Bool));
    // The open transaction's enlisted writes (connection.rb's
    // `_commit_enlisted`), boxed per thread the same way.
    db_info.class_methods.insert(
        Symbol::from("_txn_records"),
        fn_sig(
            vec![],
            Ty::Array {
                elem: std::sync::Arc::new(Ty::Class {
                    id: ClassId(Symbol::from("ActiveRecord::EnlistedRecord")),
                    args: vec![].into(),
                }),
            },
        ),
    );
    // The work `current_transaction.after_commit` holds for the COMMIT
    // (connection.rb's `_after_commit`): `^() -> nil` lambdas, boxed per
    // thread like the records above.
    db_info.class_methods.insert(
        Symbol::from("_txn_callbacks"),
        fn_sig(
            vec![],
            Ty::Array {
                elem: std::sync::Arc::new(Ty::Fn(Box::new(FnTy {
                    params: vec![].into(),
                    block: None,
                    ret: std::sync::Arc::new(Ty::Nil),
                    effects: crate::effect::EffectSet::default(),
                }))),
            },
        ),
    );
    // The tables inside a `Model.unscoped` block on this thread
    // (relation.rb's `Relation.unscoped_tables`), boxed per thread like
    // the transaction state above.
    db_info.class_methods.insert(
        Symbol::from("_unscoped_tables"),
        fn_sig(vec![], Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    );
    // The relations whose `scoping { }` block runs on this thread
    // (relation.rb's `Relation.current_scope_for`): nil until the first
    // push, which answers the list it pushed onto.
    let relation = Ty::Class { id: ClassId(Symbol::from("ActiveRecord::Relation")), args: vec![].into() };
    let scopes = Ty::Array { elem: std::sync::Arc::new(relation.clone()) };
    db_info.class_methods.insert(
        Symbol::from("_current_scopes"),
        fn_sig(vec![], Ty::Union { variants: vec![scopes.clone(), Ty::Nil].into() }),
    );
    db_info.class_methods.insert(
        Symbol::from("_push_current_scope"),
        fn_sig(vec![(Symbol::from("scope"), relation)], scopes),
    );
    classes.insert(ClassId(Symbol::from("Db")), db_info);

    // MessageDigest — the keyed-digest primitive surface, same
    // per-target-shim situation as Db above: OpenSSL under CRuby/JRuby,
    // sp_crypto FFI in the spinel binary, one contract typed here so
    // action_controller/message_verifier.rb's bodies resolve. See
    // runtime/ruby/message_digest.rbs. `pbkdf2_sha256` answers RAW
    // BYTES (an HMAC key is bytes), which is why it types Str and not
    // some digest-shaped wrapper.
    let mut digest_info = crate::analyze::ClassInfo::default();
    for name in ["hmac_sha1_hex", "hmac_sha256_hex", "hmac_sha256"] {
        digest_info.class_methods.insert(
            Symbol::from(name),
            fn_sig(
                vec![(Symbol::from("key"), Ty::Str), (Symbol::from("msg"), Ty::Str)],
                Ty::Str,
            ),
        );
    }
    digest_info.class_methods.insert(
        Symbol::from("secure_random_bytes"),
        fn_sig(vec![(Symbol::from("n"), Ty::Int)], Ty::Str),
    );
    digest_info.class_methods.insert(
        Symbol::from("secure_compare"),
        fn_sig(
            vec![(Symbol::from("a"), Ty::Str), (Symbol::from("b"), Ty::Str)],
            Ty::Bool,
        ),
    );
    for name in ["pbkdf2_sha256", "pbkdf2_sha1"] {
        digest_info.class_methods.insert(
            Symbol::from(name),
            fn_sig(
                vec![
                    (Symbol::from("secret"), Ty::Str),
                    (Symbol::from("salt"), Ty::Str),
                    (Symbol::from("iters"), Ty::Int),
                    (Symbol::from("dklen"), Ty::Int),
                ],
                Ty::Str,
            ),
        );
    }
    // AES-256-GCM, the encrypted cookie jar's cipher: encrypt answers the
    // ciphertext followed by the tag, decrypt the plaintext or "".
    let bytes = |n: &str| (Symbol::from(n), Ty::Str);
    digest_info.class_methods.insert(
        Symbol::from("aes_256_gcm_encrypt"),
        fn_sig(vec![bytes("key"), bytes("iv"), bytes("plain")], Ty::Str),
    );
    digest_info.class_methods.insert(
        Symbol::from("aes_256_gcm_decrypt"),
        fn_sig(vec![bytes("key"), bytes("iv"), bytes("ct"), bytes("tag")], Ty::Str),
    );
    classes.insert(ClassId(Symbol::from("MessageDigest")), digest_info);

    // ActiveSupport's temporal intrinsics — the same situation as Db:
    // one contract, an implementation PER TREE (the spinel Time subset
    // vs the CRuby/JRuby overlay's stdlib-backed sibling), so neither
    // implementation sits under `runtime/ruby/` where the framework
    // runtime's own typing could find it. The synthesized temporal
    // column readers call `parse_db_time`, `Base#save`'s fill_timestamps
    // calls `db_now`, the temporal writers call `format_db_time`, and
    // `_as_json_only` calls `json_time`. See
    // runtime/ruby/active_support_time_parsing.rbs, which states the
    // same signatures for a human reader.
    // Merged into whatever `ActiveSupport` surface is already
    // registered (`active_support_ext.rbs` contributes blank?/present?/
    // presence) rather than replacing it — the two halves of one module.
    let as_info = classes
        .entry(ClassId(Symbol::from("ActiveSupport")))
        .or_default();
    let str_or_nil = || Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let time_or_nil = || Ty::Union {
        variants: vec![
            Ty::Class { id: ClassId(Symbol::from("Time")), args: vec![].into() },
            Ty::Nil,
        ].into(),
    };
    as_info.class_methods.insert(
        Symbol::from("parse_db_time"),
        fn_sig(vec![(Symbol::from("str"), str_or_nil())], time_or_nil()),
    );
    as_info.class_methods.insert(
        Symbol::from("json_time"),
        fn_sig(vec![(Symbol::from("str"), str_or_nil())], str_or_nil()),
    );
    as_info.class_methods.insert(
        Symbol::from("format_db_time"),
        fn_sig(vec![(Symbol::from("value"), Ty::Untyped)], str_or_nil()),
    );
    as_info
        .class_methods
        .insert(Symbol::from("db_now"), fn_sig(vec![], Ty::Str));
}


/// Framework runtime stubs the view bodies dispatch on. Each helper
/// returns `Ty::Str` (HTML output) or `Ty::Nil` (side-effecting
/// helpers like content_for_set). Args are mostly Untyped — refining
/// per-helper is future work; the Str-typed return is what unblocks
/// downstream typing.
/// Register EVERY route helper the app generates as `-> String`.
///
/// `insert_framework_stubs` carries a hardcoded stem list ("article",
/// "comments", …) with a note saying it cannot enumerate them. It can
/// now: `lower_routes_to_library_functions` is the same source the view
/// lowerer already reads for `route_helper_names`, and it includes the
/// per-format variants (`article_json_path`) that the stem list by
/// construction cannot predict.
///
/// `or_insert` so the precise signatures the stem list (and
/// `extras_from_funcs`) register keep winning; this only fills names
/// nothing else typed. A helper left untyped is not a compile error at
/// the IR level — it is a `Value`/`String` mismatch three layers later
/// in the rust emit, which is how `encode_value(article_json_path(…))`
/// reached CI.
pub(crate) fn insert_route_helper_stubs(
    classes: &mut crate::det::HashMap<ClassId, crate::analyze::ClassInfo>,
    app: &crate::App,
) {
    use crate::dialect::AccessorKind;
    use crate::lower::typing::fn_sig;
    use crate::ty::Ty;

    let funcs = crate::lower::lower_routes_to_library_functions(app);
    if funcs.is_empty() {
        return;
    }
    let info = classes.entry(ClassId(Symbol::from("RouteHelpers"))).or_default();
    for f in &funcs {
        let name = Symbol::from(f.name.as_str());
        info.class_methods.entry(name.clone()).or_insert_with(|| {
            fn_sig(vec![(Symbol::from("args"), Ty::Untyped)], Ty::Str)
        });
        info.class_method_kinds.entry(name).or_insert(AccessorKind::Method);
    }
}

pub(crate) fn insert_framework_stubs(
    classes: &mut crate::det::HashMap<ClassId, crate::analyze::ClassInfo>,
) {
    use crate::dialect::AccessorKind;
    use crate::lower::typing::{fn_sig, fn_sig_with_block};
    use crate::ty::{FnTy, Ty};

    // Helper: tag every method on a ClassInfo as `Method` (the
    // default for framework calls — every helper, route generator,
    // and runtime function takes parens). Called once per stub.
    let tag_all_method = |info: &mut crate::analyze::ClassInfo| {
        for name in info.instance_methods.keys().cloned().collect::<Vec<_>>() {
            info.instance_method_kinds.entry(name).or_insert(AccessorKind::Method);
        }
        for name in info.class_methods.keys().cloned().collect::<Vec<_>>() {
            info.class_method_kinds.entry(name).or_insert(AccessorKind::Method);
        }
    };

    // ViewHelpers — every output helper returns String; setters return Nil.
    let mut vh = crate::analyze::ClassInfo::default();
    let untyped = Ty::Untyped;
    let any_hash = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
    let html_helpers = [
        "turbo_stream_from",
        "pagy_url_for",
        "link_to",
        "button_to",
        "button_to_raw",
        "html_escape",
        "builder_text",
        "builder_attr",
        "truncate",
        "truncate_safe",
        "word_wrap",
        "dom_id",
        "dom_class",
        "image_tag",
        "favicon_link_tag",
        "stylesheet_link_tag",
        "javascript_include_tag",
        "javascript_importmap_tags",
        "importmap_tags",
        "importmap_tags_for",
        "importmap_json_tag",
        "importmap_link_tags",
        "importmap_link_tags_for",
        "importmap_preload_tags",
        "importmap_module_tag",
        "csrf_meta_tags",
        "form_authenticity_token",
        "csp_meta_tag",
        "yield_content",
        "fields_for",
        "label",
        "text_field",
        "text_area",
        "select",
        "submit",
        "hidden_field",
        "render",
        "time_ago_in_words",
        "distance_of_time_in_words_to_now",
        "number_to_currency",
        "number_to_human",
        "number_to_human_size",
        "number_to_percentage",
        "number_to_phone",
        "number_with_delimiter",
        "number_with_precision",
        "pluralize",
        "raw",
        "safe_join",
        "tag",
        "content_tag",
        "concat",
        "class_names",
        "token_list",
    ];
    for name in html_helpers {
        // Loose signature: variadic kwargs (Untyped) → String. The
        // precise per-helper arity isn't load-bearing for typing the
        // call SITE; the body-typer just needs the return type.
        vh.class_methods.insert(
            Symbol::from(name),
            fn_sig(vec![(Symbol::from("args"), untyped.clone())], Ty::Str),
        );
    }
    // Override the loose shim for helpers whose last param is an
    // explicit `opts = {}` positional Hash. The body-typer's
    // normalize_trailing_kwargs uses the last param's TYPE to decide
    // whether a trailing kwargs Hash should flip to an explicit Hash
    // literal at the call site (Crystal doesn't auto-collect kwargs
    // into a Hash positional). With `Ty::Untyped`, normalize can't
    // tell — declare `Ty::Hash` so it can. Helpers with named-
    // keyword params (truncate, dom_id, ...) keep the loose shim:
    // their kwargs DON'T flip and bind to the right named slot under
    // Crystal's named-arg dispatch.
    let opts_hash_helpers: &[(&str, &[(&str, &Ty)])] = &[
        ("link_to", &[("text", &untyped), ("href", &Ty::Str), ("opts", &any_hash)]),
        ("button_to", &[("text", &untyped), ("href", &Ty::Str), ("opts", &any_hash)]),
        ("button_to_raw", &[("text", &Ty::Str), ("href", &Ty::Str), ("opts", &any_hash)]),
        ("stylesheet_link_tag", &[("name", &Ty::Str), ("opts", &any_hash)]),
        ("favicon_link_tag", &[("source", &Ty::Str), ("opts", &any_hash)]),
        ("tag", &[("name", &untyped), ("opts", &any_hash), ("open", &Ty::Bool)]),
        ("content_tag_html", &[("name", &Ty::Sym), ("html", &Ty::Str), ("opts", &any_hash)]),
        ("simple_format", &[("text", &Ty::Str), ("wrapper_tag", &Ty::Sym), ("opts", &any_hash)]),
    ];
    for (name, params) in opts_hash_helpers {
        let param_pairs: Vec<(Symbol, Ty)> = params
            .iter()
            .map(|(n, t)| (Symbol::from(*n), (*t).clone()))
            .collect();
        vh.class_methods.insert(
            Symbol::from(*name),
            fn_sig(param_pairs, Ty::Str),
        );
    }
    // form_with and FormBuilder stubs retired alongside the runtime
    // classes themselves: the lowerer macro-inlines form_with +
    // form.label/text_field/text_area/submit at lower time, so no
    // call site ever names `ViewHelpers.form_with` or
    // `FormBuilder.<method>` in the lowered output. The body-typer
    // doesn't need to resolve symbols that can't appear.
    //
    // Layout slot helpers — `content_for_get(:title)` / `get_slot(:title)`
    // return the previously-stored String, or nil when the slot was
    // never set. Matches the framework Ruby RBS (`String?`) and the
    // runtime semantics (`@slots.fetch(slot, nil)`). The Option<String>
    // shape lets the rust coerce path (Family 7) thread through to
    // `html_escape(content_for_get(:title))` without manual coercions.
    let option_string = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    for name in ["content_for_get", "get_slot"] {
        vh.class_methods.insert(
            Symbol::from(name),
            fn_sig(vec![(Symbol::from("name"), Ty::Sym)], option_string.clone()),
        );
    }
    vh.class_methods.insert(
        Symbol::from("turbo_frame_request?"),
        fn_sig(vec![], Ty::Bool),
    );
    vh.class_methods.insert(
        Symbol::from("turbo_frame_request_id"),
        fn_sig(vec![], option_string.clone()),
    );
    vh.class_methods.insert(
        Symbol::from("render_yield"),
        fn_sig(vec![(Symbol::from("value"), Ty::Untyped)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("render_yield_into"),
        fn_sig(
            vec![
                (Symbol::from("io"), Ty::Str),
                (Symbol::from("value"), Ty::Untyped),
            ],
            Ty::Nil,
        ),
    );
    // form_with macro-inline primitives (Wedge 1b-i). The inlined
    // form_with expansion calls these as small typed-scalar runtime
    // helpers rather than baking CSRF/_method bytes into every form
    // call site; future signed-token / CSP nonce work hooks here.
    vh.class_methods.insert(
        Symbol::from("csrf_token_hidden_input"),
        fn_sig(vec![], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("csrf_token_hidden_input_for"),
        fn_sig(vec![(Symbol::from("action"), Ty::Str), (Symbol::from("method"), Ty::Str)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("csrf_token_hidden_input_with"),
        fn_sig(vec![(Symbol::from("token"), Ty::Untyped)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("csrf_token_hidden_input_option"),
        fn_sig(
            vec![
                (Symbol::from("token"), Ty::Untyped),
                (Symbol::from("action"), Ty::Str),
                (Symbol::from("method"), Ty::Str),
            ],
            Ty::Str,
        ),
    );
    vh.class_methods.insert(
        Symbol::from("method_override_input"),
        fn_sig(vec![(Symbol::from("method"), Ty::Sym)], Ty::Str),
    );
    // `optional_value_attr(value: untyped) -> String` — used by the
    // inlined form.text_field expansion to emit ` value="..."` only
    // when the record's attribute is non-nil-non-empty. `untyped`
    // (rather than `String?`) so the call site can pass the
    // abstract Base#[] return type (`Int64 | String | … | Nil`)
    // directly without per-column casts.
    vh.class_methods.insert(
        Symbol::from("optional_value_attr"),
        fn_sig(
            vec![(Symbol::from("value"), Ty::Untyped)],
            Ty::Str,
        ),
    );
    vh.class_methods.insert(
        Symbol::from("sanitize_to_id"),
        fn_sig(vec![(Symbol::from("name"), Ty::Str)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("object_name_part"),
        fn_sig(vec![(Symbol::from("name"), Ty::Str)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("namespaced_id"),
        fn_sig(vec![(Symbol::from("namespace"), Ty::Str), (Symbol::from("id"), Ty::Str)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("object_name_id"),
        fn_sig(vec![(Symbol::from("name"), Ty::Str)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("sanitized_id_value"),
        fn_sig(vec![(Symbol::from("text"), Ty::Str)], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("radio_button_tag"),
        fn_sig(
            vec![
                (Symbol::from("name"), Ty::Untyped),
                (Symbol::from("value"), Ty::Untyped),
                (Symbol::from("checked"), Ty::Untyped),
                (Symbol::from("options"), Ty::Untyped),
            ],
            Ty::Str,
        ),
    );
    // `value_attr(value: untyped) -> String`: `optional_value_attr` that keeps a `""`.
    vh.class_methods.insert(
        Symbol::from("value_attr"),
        fn_sig(
            vec![(Symbol::from("value"), Ty::Untyped)],
            Ty::Str,
        ),
    );
    // `escape_or_empty(value: untyped) -> String` — used by the
    // inlined form.text_area expansion: returns html_escape(value)
    // when non-nil, "" when nil. Same untyped rationale as
    // `optional_value_attr` above.
    vh.class_methods.insert(
        Symbol::from("escape_or_empty"),
        fn_sig(
            vec![(Symbol::from("value"), Ty::Untyped)],
            Ty::Str,
        ),
    );
    // The broadcast-render bracket pair — the broadcast lowerings wrap
    // their SYNTHESIZED renders as
    // `broadcast_render(begin_broadcast_render, <render>)` so
    // `csrf_token_hidden_input` omits the token input, matching Rails'
    // session-less broadcast renderer. Two plain calls (left-to-right
    // argument evaluation raises the flag before the render runs) —
    // see the runtime method's comment for why not a block or a proc.
    vh.class_methods.insert(
        Symbol::from("begin_broadcast_render"),
        fn_sig(vec![], Ty::Str),
    );
    vh.class_methods.insert(
        Symbol::from("broadcast_render"),
        fn_sig(
            vec![(Symbol::from("_armed"), Ty::Str), (Symbol::from("html"), Ty::Str)],
            Ty::Str,
        ),
    );
    // `url_for_path(path)` — the URL a jbuilder `<x>_url` answers
    // (runtime/ruby/action_view/view_helpers.rb). Typed here so the
    // jbuilder pair that encodes it sees a String, not an unknown the
    // rust emitter would pass to `encode_value` as a `Value`.
    vh.class_methods.insert(
        Symbol::from("url_for_path"),
        fn_sig(vec![(Symbol::from("path"), Ty::Str)], Ty::Str),
    );
    let nil_helpers = ["content_for_set", "content_for", "set_flash", "flash"];
    for name in nil_helpers {
        vh.class_methods.insert(
            Symbol::from(name),
            fn_sig(vec![(Symbol::from("args"), untyped.clone())], Ty::Nil),
        );
    }
    tag_all_method(&mut vh);
    // Canonical Rails-style nested path; body-typer's Const-arm
    // bare-name expansion swaps `Const { path: ["ViewHelpers"] }`
    // (from app/view source code) to the full path via this registry
    // entry. Lowerer-synthesized refs (`view_helpers_call`) also
    // resolve through the same key.
    classes.insert(ClassId(Symbol::from("ActionView::ViewHelpers")), vh);

    // `ActionView::Base.new.form_with` is the cache-observable entry
    // planted at each Ruby-family form site (`form_with::form_with_entry`).
    // The method returns nil; the markup is the expansion that
    // follows. `.new` already types as an instance of the receiver.
    // Without this stub the zero-arg call stays `Ty::Var`, and the
    // lowered real-blog residual is no longer zero.
    let mut av_base = crate::analyze::ClassInfo::default();
    av_base.class_methods.insert(
        Symbol::from("_form_with_entry"),
        fn_sig(vec![], Ty::Nil),
    );
    av_base.instance_methods.insert(
        Symbol::from("form_with"),
        fn_sig(vec![], Ty::Nil),
    );
    tag_all_method(&mut av_base);
    classes.insert(ClassId(Symbol::from("ActionView::Base")), av_base);

    // `Turbo::Streams::TagBuilder.new(Turbo::Streams::ViewContext.new(ActionController::Current.controller, ...))`
    // emitted by view lowering for custom `on_load(:turbo_streams_tag_builder)` actions.
    {
        let ac_current = classes.entry(ClassId(Symbol::from("ActionController::Current"))).or_default();
        ac_current
            .class_methods
            .entry(Symbol::from("controller"))
            .or_insert_with(|| fn_sig(vec![], untyped.clone()));
        ac_current
            .class_method_kinds
            .entry(Symbol::from("controller"))
            .or_insert(AccessorKind::Method);

        let vc_id = ClassId(Symbol::from("Turbo::Streams::ViewContext"));
        let vc = classes.entry(vc_id.clone()).or_default();
        vc.class_methods
            .entry(Symbol::from("new"))
            .or_insert_with(|| fn_sig(vec![], Ty::Class { id: vc_id.clone(), args: vec![].into() }));
        vc.class_method_kinds
            .entry(Symbol::from("new"))
            .or_insert(AccessorKind::Method);

        let tb_id = ClassId(Symbol::from("Turbo::Streams::TagBuilder"));
        let tb = classes.entry(tb_id.clone()).or_default();
        tb.class_methods
            .entry(Symbol::from("new"))
            .or_insert_with(|| fn_sig(vec![], Ty::Class { id: tb_id.clone(), args: vec![].into() }));
        tb.class_method_kinds
            .entry(Symbol::from("new"))
            .or_insert(AccessorKind::Method);
    }

    // RouteHelpers — every `_path` / `_url` helper returns String.
    // Catch-all: the typer's `Class { id }` lookup returns Untyped if
    // the method isn't in the table; we can't enumerate every
    // `<resource>_path` here, so we register a single permissive entry
    // that covers the most common ones used in real-blog. A
    // catch-all "any method on RouteHelpers returns String" would
    // need typer support that doesn't exist yet.
    let mut rh = crate::analyze::ClassInfo::default();
    let route_stems = [
        "article", "articles", "comment", "comments", "root",
        "new_article", "edit_article", "new_comment", "edit_comment",
        "article_comment", "article_comments", "new_article_comment",
        "edit_article_comment",
    ];
    for stem in route_stems {
        for suffix in ["path", "url"] {
            let name = format!("{stem}_{suffix}");
            rh.class_methods.insert(
                Symbol::from(name),
                fn_sig(vec![(Symbol::from("args"), untyped.clone())], Ty::Str),
            );
        }
    }
    tag_all_method(&mut rh);
    classes.insert(ClassId(Symbol::from("RouteHelpers")), rh);

    // Inflector — pluralize/singularize.
    let mut inf = crate::analyze::ClassInfo::default();
    inf.class_methods.insert(
        Symbol::from("pluralize"),
        fn_sig(
            vec![(Symbol::from("count"), Ty::Int), (Symbol::from("word"), Ty::Str)],
            Ty::Str,
        ),
    );
    inf.class_methods.insert(
        Symbol::from("pluralize_formatted"),
        fn_sig(
            vec![(Symbol::from("count"), Ty::Str), (Symbol::from("word"), Ty::Str)],
            Ty::Str,
        ),
    );
    inf.class_methods.insert(
        Symbol::from("pluralize_count_label"),
        fn_sig(
            vec![(
                Symbol::from("count"),
                Ty::Union {
                    variants: vec![Ty::Str, Ty::Int, Ty::Float, Ty::Bool, Ty::Nil].into(),
                },
            )],
            Ty::Str,
        ),
    );
    inf.class_methods.insert(
        Symbol::from("pluralize_formatted_with"),
        fn_sig(
            vec![
                (Symbol::from("count"), Ty::Str),
                (Symbol::from("singular"), Ty::Str),
                (
                    Symbol::from("plural"),
                    Ty::Union { variants: vec![Ty::Str, Ty::Bool, Ty::Nil].into() },
                ),
            ],
            Ty::Str,
        ),
    );
    inf.class_methods.insert(
        Symbol::from("singularize"),
        fn_sig(vec![(Symbol::from("word"), Ty::Str)], Ty::Str),
    );
    tag_all_method(&mut inf);
    classes.insert(ClassId(Symbol::from("Inflector")), inf);

    // JsonBuilder — encode_value / encode_string. Used by lowered
    // `*.json.jbuilder` templates (see `jbuilder_to_library`). Both
    // return String; encode_value takes Untyped because it dispatches
    // on the dynamic value type at runtime.
    let mut jb = crate::analyze::ClassInfo::default();
    jb.class_methods.insert(
        Symbol::from("encode_value"),
        fn_sig(vec![(Symbol::from("v"), Ty::Untyped)], Ty::Str),
    );
    jb.class_methods.insert(
        Symbol::from("encode_string"),
        fn_sig(
            vec![(Symbol::from("s"), Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() })],
            Ty::Str,
        ),
    );
    tag_all_method(&mut jb);
    classes.insert(ClassId(Symbol::from("JsonBuilder")), jb);

    // Db — see `insert_db_stub` (shared with the runtime-transpile
    // pre-seed; runtime/ruby/active_record/connection.rb calls Db
    // directly).
    insert_db_stub(classes);

    // ActiveRecord — the module functions a lowered app body calls
    // (runtime/ruby/active_record/base.rb). `lower_bound` is the run
    // lookup in the `includes(:assoc)` distribute the Arel visitor
    // emits; the controller body is re-typed after that rewrite, and an
    // unresolved call there would erase the run bounds' Integer to
    // untyped — which the strict targets then index wrongly.
    if !classes.contains_key(&ClassId(Symbol::from("ActiveRecord"))) {
        use crate::lower::typing::fn_sig;
        let int_array = || crate::ty::Ty::Array { elem: std::sync::Arc::new(crate::ty::Ty::Int) };
        let mut ar = crate::analyze::ClassInfo::default();
        ar.class_methods.insert(
            Symbol::from("lower_bound"),
            fn_sig(
                vec![(Symbol::from("sorted"), int_array()), (Symbol::from("value"), crate::ty::Ty::Int)],
                crate::ty::Ty::Int,
            ),
        );
        classes.insert(ClassId(Symbol::from("ActiveRecord")), ar);
    }

    // Params — narrowing accessors over the recursive request-params
    // tree (runtime/ruby/params.rb). The synthesized `<Resource>Params.
    // from_raw` calls these instead of open-coding `is_a?` narrowing at
    // each field, so the type test lives in ONE body written in the one
    // shape every emitter handles rather than in generated code whose
    // position each emitter has to recognize.
    insert_params_stub(classes);

    // String — register `new` returning Ty::Str so the lowered
    // `io = String.new` produces a Str-typed local; downstream
    // `io << X` then dispatches through the primitive str_method
    // table (which already covers `<<`). Without this, `io` would
    // type as Class(String) and `<<` falls through to unregistered-
    // class behavior.
    let mut str_class = crate::analyze::ClassInfo::default();
    str_class.class_methods.insert(
        Symbol::from("new"),
        fn_sig(vec![], Ty::Str),
    );
    tag_all_method(&mut str_class);
    classes.insert(ClassId(Symbol::from("String")), str_class);

    // Broadcasts — re-stub here so view-only callers don't need to
    // remember to add it themselves.
    let _ = any_hash; // captured by html_helpers above
    let mut bc = crate::analyze::ClassInfo::default();
    // Broadcasts.* takes a kwargs bag (`**opts`); see
    // `model_to_library::broadcasts_class_info` for the rationale on
    // marking the param `KeywordRest` so the body-typer's
    // normalize_trailing_kwargs leaves the call's `kwargs: true` flag
    // alone (preserves the bare named-args call shape across targets).
    let opts_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
    let bc_sig = Ty::Fn(Box::new(FnTy {
        params: vec![crate::ty::Param {
            name: Symbol::from("opts"),
            ty: opts_ty.into(),
            kind: crate::ty::ParamKind::KeywordRest,
        }].into(),
        block: None,
        ret: std::sync::Arc::new(Ty::Nil),
        effects: crate::effect::EffectSet::pure(),
    }));
    for name in ["prepend", "replace", "remove", "append"] {
        bc.class_methods.insert(Symbol::from(name), bc_sig.clone());
    }
    // `turbo_stream_fragment(action, target, html) -> String` — the
    // `<turbo-stream>` composer a `.turbo_stream.erb` template lowers
    // onto. Hand-written per target beside the broadcast methods, so
    // the markup has one owner rather than a second copy in the lowerer.
    bc.class_methods.insert(
        Symbol::from("turbo_stream_fragment"),
        crate::lower::typing::fn_sig(
            vec![
                (Symbol::from("action"), Ty::Str),
                (Symbol::from("target"), Ty::Str),
                (Symbol::from("html"), Ty::Str),
            ],
            Ty::Str,
        ),
    );
    bc.class_methods.insert(
        Symbol::from("turbo_stream_fragment_with"),
        crate::lower::typing::fn_sig(
            vec![
                (Symbol::from("action"), Ty::Str),
                (Symbol::from("target"), Ty::Str),
                (Symbol::from("html"), Ty::Str),
                (Symbol::from("attributes"), Ty::Str),
            ],
            Ty::Str,
        ),
    );
    tag_all_method(&mut bc);
    classes.insert(ClassId(Symbol::from("Broadcasts")), bc);

    // Importmap — `Importmap.pins -> Array<Record{name: Str, path: Str}>`,
    // `Importmap.entry -> Str`. The view lowerer's
    // `JavascriptImportmapTags` rewrite emits Send calls on
    // `Importmap` (used to be `Importmap::PINS` const access);
    // the typer needs to resolve them or the body has untyped
    // sub-expressions and the residual ratchet trips. Each pin is a
    // record with two fixed fields, mirroring the importmap lowerer
    // (`importmap_to_library`). Record (rather than `Hash<Sym, Str>`)
    // keeps `p[:name]` access typed across strict targets — Crystal
    // parses `{name: ..., path: ...}` as `NamedTuple`, which matches
    // `Ty::Record` but conflicts with `Hash`.
    let mut im = crate::analyze::ClassInfo::default();
    let pin_record_ty = {
        let mut fields = indexmap::IndexMap::new();
        fields.insert(Symbol::from("name"), Ty::Str);
        fields.insert(Symbol::from("path"), Ty::Str);
        Ty::Record { row: crate::ty::Row { fields: fields.into(), rest: None } }
    };
    im.class_methods.insert(
        Symbol::from("pins"),
        fn_sig(vec![], Ty::Array { elem: std::sync::Arc::new(pin_record_ty) }),
    );
    im.class_methods.insert(
        Symbol::from("entry"),
        fn_sig(vec![], Ty::Str),
    );
    tag_all_method(&mut im);
    classes.insert(ClassId(Symbol::from("Importmap")), im);

    // FormBuilder stub retired — see the `form_with` comment above
    // (form.label/text_field/text_area/submit dispatch inline-
    // expands at lower time, so the body-typer never resolves
    // FormBuilder instance methods in a lowered view).

    // ErrorCollection — what `record.errors` returns. `each` yields
    // a String message (Spinel-shape: errors are stored as flat
    // String messages, not ActiveModel::Error objects). `empty?`
    // and `count` cover the common predicates view bodies use.
    let mut ec = crate::analyze::ClassInfo::default();
    ec.instance_methods.insert(
        Symbol::from("each"),
        fn_sig_with_block(vec![], Some(Ty::Str), Ty::Nil),
    );
    ec.instance_methods.insert(Symbol::from("empty?"), fn_sig(vec![], Ty::Bool));
    ec.instance_methods.insert(Symbol::from("any?"), fn_sig(vec![], Ty::Bool));
    ec.instance_methods.insert(Symbol::from("count"), fn_sig(vec![], Ty::Int));
    ec.instance_methods.insert(Symbol::from("size"), fn_sig(vec![], Ty::Int));
    ec.instance_methods.insert(Symbol::from("length"), fn_sig(vec![], Ty::Int));
    ec.instance_methods.insert(
        Symbol::from("full_messages"),
        fn_sig(vec![], Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    );
    ec.instance_methods.insert(
        Symbol::from("[]"),
        fn_sig(
            vec![(Symbol::from("attr"), Ty::Sym)],
            Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
        ),
    );
    tag_all_method(&mut ec);
    classes.insert(ClassId(Symbol::from("ErrorCollection")), ec);

    // ActionController::Parameters used to be seeded here so the
    // body-typer could resolve `params.require(...).to_h` chains. As
    // of the Parameters retirement, `@params` is a plain
    // `Hash[String, untyped]` and Hash's primitive method surface is
    // a builtin — no per-class seed needed.

    // ActionDispatch::Flash — what `controller.flash` is post-Phase-
    // 2.5(b) (was HashWithIndifferentAccess). Typed `notice`/`alert`
    // fields + HWIA-shape shim methods. Controllers read
    // `@flash[:notice]` / write `@flash[:notice] = "..."`; the lowerer
    // emits these as Send-`[]` / Send-`[]=` calls and the typer
    // resolves them through this stub.
    let mut flash_cls = crate::analyze::ClassInfo::default();
    let nullable_str = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    flash_cls.instance_methods.insert(
        Symbol::from("[]"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], nullable_str.clone()),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("[]="),
        fn_sig(
            vec![(Symbol::from("key"), Ty::Sym), (Symbol::from("value"), nullable_str.clone())],
            nullable_str.clone(),
        ),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("fetch"),
        fn_sig(
            vec![(Symbol::from("key"), Ty::Sym), (Symbol::from("default"), nullable_str.clone())],
            nullable_str.clone(),
        ),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("key?"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], Ty::Bool),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("has_key?"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], Ty::Bool),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("delete"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], nullable_str.clone()),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("length"),
        fn_sig(vec![], Ty::Int),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("size"),
        fn_sig(vec![], Ty::Int),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("empty?"),
        fn_sig(vec![], Ty::Bool),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("to_h"),
        fn_sig(vec![], Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) }),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("to_session_value"),
        fn_sig(vec![], Ty::Union { variants: vec![Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(Ty::Union { variants: vec![
                Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
                Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) },
            ].into() }),
        }, Ty::Nil].into() }),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("notice"),
        fn_sig(vec![], nullable_str.clone()),
    );
    flash_cls.instance_methods.insert(
        Symbol::from("alert"),
        fn_sig(vec![], nullable_str.clone()),
    );
    tag_all_method(&mut flash_cls);
    classes.insert(ClassId(Symbol::from("ActionDispatch::Flash")), flash_cls);

    // ActionDispatch::Session — empty for real-blog (no session keys
    // exercised). Shim methods registered so `@session.length()` and
    // friends resolve. Values typed Untyped (Hash-backed storage).
    let mut session_cls = crate::analyze::ClassInfo::default();
    session_cls.instance_methods.insert(
        Symbol::from("[]"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], Ty::Untyped),
    );
    session_cls.instance_methods.insert(
        Symbol::from("[]="),
        fn_sig(
            vec![(Symbol::from("key"), Ty::Sym), (Symbol::from("value"), Ty::Untyped)],
            Ty::Untyped,
        ),
    );
    session_cls.instance_methods.insert(
        Symbol::from("fetch"),
        fn_sig(
            vec![(Symbol::from("key"), Ty::Sym), (Symbol::from("default"), Ty::Untyped)],
            Ty::Untyped,
        ),
    );
    session_cls.instance_methods.insert(
        Symbol::from("key?"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], Ty::Bool),
    );
    session_cls.instance_methods.insert(
        Symbol::from("has_key?"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], Ty::Bool),
    );
    session_cls.instance_methods.insert(
        Symbol::from("delete"),
        fn_sig(vec![(Symbol::from("key"), Ty::Sym)], Ty::Untyped),
    );
    session_cls.instance_methods.insert(
        Symbol::from("length"),
        fn_sig(vec![], Ty::Int),
    );
    session_cls.instance_methods.insert(
        Symbol::from("size"),
        fn_sig(vec![], Ty::Int),
    );
    session_cls.instance_methods.insert(
        Symbol::from("empty?"),
        fn_sig(vec![], Ty::Bool),
    );
    session_cls.instance_methods.insert(
        Symbol::from("to_h"),
        fn_sig(
            vec![],
            Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) },
        ),
    );
    tag_all_method(&mut session_cls);
    classes.insert(ClassId(Symbol::from("ActionDispatch::Session")), session_cls);
}

// ── view-name → module / arg / method helpers ────────────────────

pub(crate) fn split_view_name(name: &str) -> (&str, &str) {
    name.rsplit_once('/').unwrap_or(("", name))
}

/// Module the view's method lives under: `Views::Articles` for an
/// `articles/...` view. Empty `dir` (uncommon — top-level view) maps
/// to the bare `Views` module.
pub(crate) fn view_module_id(dir: &str) -> ClassId {
    if dir.is_empty() {
        return ClassId(Symbol::from("Views"));
    }
    let camelized = camelize_path(&snake_case(dir));
    ClassId(Symbol::from(format!("Views::{camelized}")))
}

/// Pick the single positional parameter name for a view. Action views
/// (`articles/index`) take the plural collection (`articles`); show /
/// new / edit / create / update / destroy + partials take the singular
/// (`article`). Layouts take `body` (the rendered inner-view string;
/// bare `yield` in the layout source resolves to this local). Top-
/// level views with no resource directory fall back to an empty arg
/// name (no positional param).
/// Run the body-typer over a method's body so Send dispatch sees
/// typed receivers. Per-method (no cross-method registry) since
/// view methods are independent and view-body Send patterns
/// resolve through primitive method tables (Array / String / Hash)
/// that don't need a class registry.
fn type_method_body(method: &mut MethodDef) {
    // Seed the registry with framework stubs (ViewHelpers,
    // RouteHelpers, FormBuilder, ...) so the body-typer's bare-Const
    // expansion can resolve `ViewHelpers.dom_id(...)` to the full
    // path `ActionView::ViewHelpers.dom_id(...)`. The single-view
    // lowerer is invoked from the Spinel/Ruby per-view emit path
    // where no shared cross-class registry exists; without these
    // stubs, the rewrite fails silently and Ruby gets bare refs
    // that can't resolve under nested-module lexical scope.
    let mut classes: crate::det::HashMap<
        crate::ident::ClassId,
        crate::analyze::ClassInfo,
    > = crate::det::HashMap::default();
    insert_framework_stubs(&mut classes);
    let typer = crate::analyze::BodyTyper::new(&classes);
    let mut ctx = crate::analyze::Ctx::default();
    if let Some(crate::ty::Ty::Fn(fn_ty)) = &method.signature {
        let crate::ty::FnTy { params, .. } = &**fn_ty;
        for (param, sig) in method.params.iter().zip(params.iter()) {
            ctx.local_bindings.insert(param.name.clone(), (*sig.ty).clone());
        }
    }
    if let Some(enclosing) = &method.enclosing_class {
        ctx.self_ty = Some(crate::ty::Ty::Class {
            id: crate::ident::ClassId(enclosing.clone()),
            args: vec![].into(),
        });
    }
    typer.analyze_expr(&mut method.body, &ctx);
}

/// Build a `Ty::Fn` signature for the synthesized view method.
/// Lets the body-typer propagate types through the body (so e.g.
/// `articles.empty?` resolves to Array's `.empty?` dispatch and
/// renders correctly per-target). Without this, params come through
/// as `Ty::Untyped` and emit-side type-aware dispatch falls through.
pub(crate) fn build_view_signature(
    stem: &str,
    dir: &str,
    is_partial: bool,
    arg_name: &str,
    extra_params: &[String],
    known_models: &[String],
) -> Option<crate::ty::Ty> {
    use crate::ty::{FnTy, Param as TyParam, ParamKind, Ty};

    if arg_name.is_empty() && extra_params.is_empty() {
        return None;
    }

    let model_class = camelize_path(&crate::naming::singularize_last(dir));
    let model_known = known_models.iter().any(|m| m == &model_class);

    // Type for the main arg (when present).
    let arg_ty = if arg_name.is_empty() {
        None
    } else if is_layout_dir(dir, is_partial) {
        // `body` arg of a layout — the rendered inner HTML.
        Some(Ty::Str)
    } else if !is_partial && stem == "index" {
        // `articles` — Array<Article> when the model is known,
        // otherwise Array<Untyped>.
        if model_known {
            Some(Ty::Array {
                elem: std::sync::Arc::new(Ty::Class {
                    id: crate::ident::ClassId(crate::ident::Symbol::from(model_class.as_str())),
                    args: vec![].into(),
                }),
            })
        } else {
            Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) })
        }
    } else {
        // Show / edit / new / partial: arg is the model itself.
        if model_known {
            Some(Ty::Class {
                id: crate::ident::ClassId(crate::ident::Symbol::from(model_class.as_str())),
                args: vec![].into(),
            })
        } else {
            Some(Ty::Untyped)
        }
    };

    let mut sig_params: Vec<TyParam> = Vec::new();
    if let Some(t) = arg_ty {
        sig_params.push(TyParam {
            name: crate::ident::Symbol::from(arg_name),
            ty: t.into(),
            kind: ParamKind::Required,
        });
    }
    // Extra params (`notice`, `alert`, …) — nullable strings.
    for n in extra_params {
        sig_params.push(TyParam {
            name: crate::ident::Symbol::from(n.as_str()),
            ty: extra_param_ty(n).into(),
            kind: ParamKind::Optional,
        });
    }

    Some(Ty::Fn(Box::new(FnTy {
        params: sig_params.into(),
        block: None,
        ret: std::sync::Arc::new(Ty::Str),
        effects: crate::effect::EffectSet::default(),
    })))
}

/// The argument contract an action view expects from its controller: the
/// read-ivars it takes positionally, plus whether it references the
/// `action_name`/`controller_name` controller-context helpers (which the
/// controller then passes as literals — but ONLY to views that use them,
/// so views/targets that don't gain no extra params).
#[derive(Default)]
pub(crate) struct ViewArgs {
    pub ivars: Vec<Symbol>,
    pub uses_action_name: bool,
    pub uses_controller_name: bool,
    /// The view's `url_for` options hash needs the request's path
    /// parameters (see `extra_params::collect_extra_params`).
    pub uses_path_parameters: bool,
    /// True when the view is lowered through `jbuilder_to_library` (takes only
    /// `ivars`, no flash/context/locals). JSON ERB views have `is_jbuilder: false`.
    pub is_jbuilder: bool,
    /// Explicit template locals (`render template: ..., locals: { ... }` or
    /// `<%# locals: (...) %>`), sorted and appended after flash/context extras.
    /// Each entry is `(raw_key, needs_presence_flag)`: when `needs_presence_flag`
    /// is true (a non-strict template local colliding with flash/context), the
    /// view expects a companion boolean presence argument right after the value
    /// so explicit `nil` overrides flash/context while an omitted key falls back.
    pub locals: Vec<(Symbol, bool)>,
}

/// Map `(view-module, action-stem) -> ViewArgs` for the controller's
/// render rewrite. Keyed to match `views_module_name(controller)` (which
/// equals `camelize(snake_case(dir))`) plus the rendered action. Only
/// HTML, non-partial, non-layout views participate.
/// Union of `locals:` key names per partial, across every render call
/// site in the app (views, controller actions, library-class bodies —
/// lobsters' ApplicationHelper#link_post renders from a helper).
/// Rails' contract is that a partial's locals are exactly what callers
/// pass; these names become the partial's trailing nil-default params.
/// Values are SORTED so every producer (def site, view-side emit map,
/// controller-side contract map) agrees on positions even when one of
/// them sees fewer call sites.
/// `defined?(<form_local>)` → `true` in a bound partial: the binding
/// exists precisely because every caller passes the builder, so the
/// guard is statically satisfied (its else-branch — typically a
/// standalone `form_with` fallback — stays in the tree as dead code
/// that still lowers through the normal form machinery). `defined?`
/// ingests as `Send(None, :defined?, [Var(name)])`.
fn fold_defined_form_local(body: &Expr, form_local: &str) -> Expr {
    fn walk(e: &Expr, form_local: &str) -> Expr {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
            if method.as_str() == "defined?" && args.len() == 1 {
                let named = match &*args[0].node {
                    ExprNode::Var { name, .. } => name.as_str() == form_local,
                    ExprNode::Send { recv: None, method, args, block: None, .. } => {
                        method.as_str() == form_local && args.is_empty()
                    }
                    _ => false,
                };
                if named {
                    return Expr::new(
                        e.span,
                        ExprNode::Lit { value: Literal::Bool { value: true } },
                    );
                }
            }
        }
        let mut out = e.clone();
        out.node.for_each_child_mut(&mut |c| {
            *c = walk(c, form_local);
        });
        out
    }
    walk(body, form_local)
}

pub(crate) use form_builder::hands_names as hands_builder_names;

/// A partial that receives a form builder as a LOCAL (`render partial:
/// "stories/form", locals: { story: @story, f: f }` from inside
/// `form_with model: @story do |f|`). No FormBuilder object exists at
/// runtime — the macro-inline retirement constructs none, so the `f`
/// local the render site passes is a NameError waiting to happen — and
/// the partial's `f.*` calls had no binding to inline against (every
/// one fell to the default escape path). The binding is re-derived at
/// COMPILE time instead: the form local seeds the partial's
/// FormBuilderBinding, `f.*` calls inline exactly as in the defining
/// template, `f.object` reads substitute to the record local, and the
/// form local drops out of the partial's interface entirely
/// (`render_locals_keys` filters it, so neither the param nor the
/// call-site arg exists).
///
/// Requirements, all conservative: a RECORD local must ride alongside
/// (the locals entry whose value is the form's model expr or
/// `f.object`) — it doubles as the model_name (lobsters passes
/// `story: @story` / `story: f.object`; Rails derives the name from
/// the model class, and the record local names it identically at every
/// corpus site). Inference is transitive — a bound partial forwarding
/// its own form local binds the next one (stories/_form →
/// stories/_form_errors) — and callers must AGREE: conflicting
/// bindings poison the partial (its `f.*` calls stay honest residue).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PartialFormBinding {
    pub(crate) form_local: String,
    pub(crate) record_local: String,
    pub(crate) model_name: String,
    /// The defining form's typed model, whose param_key names the fields
    /// over the record local's name (`bot: @bot` holding a User is
    /// `user[name]` in Rails).
    pub(crate) model_class: Option<String>,
    /// True when the defining `form_with` set an explicit `scope:`: forwarded
    /// partials must keep that scope rather than letting `f.object`'s model
    /// class overwrite `model_name`.
    pub(crate) scoped: bool,
    /// The defining `form_with`'s `namespace:` — a partial's fields
    /// belong to that form, so they carry its id prefix too.
    pub(crate) id_prefix: String,
    /// The defining form's `builder:` class, which the partial builds again when it overrides a stock field.
    pub(crate) builder: Option<String>,
    /// The defining form's options with a literal value, which Rails hands the builder (`layout: :horizontal`).
    pub(crate) builder_options: Vec<(Symbol, Literal)>,
    /// True when the defining `form_with` had no backing model record (`scope:` / `url:` only, `f.object == nil`).
    pub(crate) recordless: bool,
    /// The local the caller hands the builder's names in, where some caller's are known only when it runs.
    pub(crate) name_local: Option<String>,
    /// The local it hands the builder's `index` in, where the partial reads it.
    pub(crate) index_local: Option<String>,
}

pub(crate) fn partial_form_bindings(
    views: &[View],
    library_classes: &[crate::dialect::LibraryClass],
) -> crate::det::HashMap<ViewKey, PartialFormBinding> {
    partial_form_bindings_and_conflicts(views, library_classes).0
}

/// Not left silent: an unbound partial's builder calls and its callers' `f: f` name a local nothing defines.
pub(crate) fn conflicting_partial_form_bindings(app: &crate::App) -> Vec<crate::diagnostic::Diagnostic> {
    let (_, poisoned) = partial_form_bindings_and_conflicts(&app.views, &app.library_classes);
    let stems = PartialStems::of(&app.views);
    let mut out = Vec::new();
    for view in &app.views {
        let Some(key) = view_key_of(view, &stems) else { continue };
        if !poisoned.contains(&key) {
            continue;
        }
        let mut diagnostic = crate::lower::residue_diagnostic(
            "view_to_library",
            "partial-form-binding",
            view.body.span,
            "every render handing the partial a form builder must name the same record and form",
            format!("partial `{}` is handed form builders that bind it differently; its builder calls cannot be lowered", view.name.as_str()),
        );
        diagnostic.severity = crate::diagnostic::Severity::Error;
        out.push(diagnostic);
    }
    out
}

fn partial_form_bindings_and_conflicts(
    views: &[View],
    library_classes: &[crate::dialect::LibraryClass],
) -> (crate::det::HashMap<ViewKey, PartialFormBinding>, crate::det::HashSet<ViewKey>) {
    use crate::det::{HashMap, HashSet};
    let overrides = crate::lower::view::form_builder_overrides_in(library_classes);

    // A "simple reference" — the shapes a form's record expr and a
    // locals value can share (`@story`, a bare local).
    fn simple_ref(e: &Expr) -> Option<String> {
        match &*e.node {
            ExprNode::Ivar { name } => Some(format!("@{}", name.as_str())),
            ExprNode::Var { name, .. } => Some(name.as_str().to_string()),
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                Some(method.as_str().to_string())
            }
            _ => None,
        }
    }

    fn is_form_object_read(e: &Expr, form_param: &str) -> bool {
        let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
            return false;
        };
        method.as_str() == "object"
            && args.is_empty()
            && simple_ref(r).is_some_and(|n| n == form_param)
    }

    /// Collect `(partial key, binding)` edges from render calls under a
    /// form scope (`form_param` names the builder; `record_refs` the
    /// spellings that mean "the record").
    fn render_edges(
        e: &Expr,
        own_dir: Option<&str>,
        form_param: &str,
        record_refs: &HashSet<String>,
        id_prefix: &str,
        form: &FormScope,
        stems: &PartialStems,
        out: &mut Vec<(ViewKey, PartialFormBinding)>,
    ) {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
            if (method.as_str() == "render" || method.as_str() == "render_to_string")
                && !args.is_empty()
            {
                // The partial's path and its locals hash, from EITHER
                // spelling. `render partial: "x", locals: { … }` names
                // both under keywords; the shorthand `render "x", form:
                // form, bot: @bot` puts the path positionally and the
                // locals in the trailing kwargs hash. Both are the same
                // call to Rails, and `render_locals_keys` — the function
                // that derives the partial's SIGNATURE — has always read
                // both. Reading only the keyword form here is what left
                // campfire's `accounts/bots/_form` unbound: its `form.*`
                // calls stayed as sends against a `form` local that the
                // signature filter had already removed, so the emitted
                // partial called its OWN module function `form()` and
                // died on arity.
                fn collect_hash_entries<'a>(expr: &'a Expr, out: &mut Vec<&'a (Expr, Expr)>) {
                    match &*expr.node {
                        ExprNode::Hash { entries, .. } => out.extend(entries.iter()),
                        ExprNode::KeywordSplat { value } => collect_hash_entries(value, out),
                        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                            if method.as_str() == "merge" && args.len() == 1 =>
                        {
                            collect_hash_entries(r, out);
                            collect_hash_entries(&args[0], out);
                        }
                        _ => {}
                    }
                }
                let mut locals_entries: Vec<&(Expr, Expr)> = Vec::new();
                let partial_path: Option<String> = match &*args[0].node {
                    ExprNode::Hash { entries, kwargs: true } => {
                        let mut p = None;
                        for (k, v) in entries {
                            let key = match &*k.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                                _ => "",
                            };
                            match key {
                                "partial" | "layout" => {
                                    if let ExprNode::Lit { value: Literal::Str { value } } = &*v.node {
                                        p = Some(value.clone());
                                    }
                                }
                                "locals" => {
                                    collect_hash_entries(v, &mut locals_entries);
                                }
                                _ => {}
                            }
                        }
                        p
                    }
                    ExprNode::Lit { value: Literal::Str { value: pname } } => {
                        if let Some(h) = args.get(1) {
                            collect_hash_entries(h, &mut locals_entries);
                        }
                        Some(pname.clone())
                    }
                    _ => None,
                };
                {
                    let mut partial: Option<String> = partial_path;
                    let mut form_local: Option<String> = None;
                    let mut record_local: Option<String> = None;
                    let mut name_local: Option<String> = None;
                    let mut index_local: Option<String> = None;
                    let mut record_class: Option<String> = None;
                    if !locals_entries.is_empty() {
                        let builder = locals_entries.iter().find_map(|(k, v)| match &*k.node {
                            ExprNode::Lit { value: Literal::Sym { value } } if simple_ref(v).is_some_and(|n| n == form_param) => Some(value.as_str()),
                            _ => None,
                        });
                        for (lk, lv) in &locals_entries {
                            let ExprNode::Lit { value: Literal::Sym { value: lname } } =
                                &*lk.node
                            else {
                                continue;
                            };
                            // The builder's own, not any local spelled so.
                            let of_builder = |what: &str| builder.is_some_and(|b| lname.as_str() == format!("__{b}_{what}"));
                            if of_builder("name") {
                                name_local = Some(lname.as_str().to_string());
                                continue;
                            }
                            if of_builder("index") {
                                index_local = Some(lname.as_str().to_string());
                                continue;
                            }
                            if is_form_object_read(lv, form_param)
                                && let Some(crate::ty::Ty::Class { id, .. }) = lv.ty.as_ref().map(|t| t.peel_nilable())
                            {
                                record_class = Some(id.0.as_str().to_string());
                            }
                            if simple_ref(lv).is_some_and(|n| n == form_param) {
                                form_local = Some(lname.as_str().to_string());
                            } else if simple_ref(lv)
                                .is_some_and(|n| record_refs.contains(&n))
                                || is_form_object_read(lv, form_param)
                            {
                                record_local = Some(lname.as_str().to_string());
                            }
                        }
                    }
                    // A nested builder handed without its names is Rails' object, which the partial calls.
                    if form_local.is_none() || (form.nested && name_local.is_none()) {
                        partial = None;
                    }
                    if let (Some(p), Some(form_local), Some(record_local)) =
                        (partial, form_local, record_local)
                    {
                        // `ingest::form_partial_record`'s local is no model's name, and an explicit
                        // `scope:` on `form_with` governs the parameter prefix over the record local's name.
                        let model_name = if record_local.starts_with("__") || form.scoped { form.model_name.clone() } else { Some(record_local.clone()) };
                        if let Some(key) = partial_name_to_key_from(&p, own_dir, stems)
                            && let Some(model_name) = model_name
                        {
                            out.push((
                                key,
                                PartialFormBinding {
                                    form_local,
                                    record_local,
                                    // The names are the caller's to give: no two callers' differ in this.
                                    model_name: if name_local.is_some() { form_builder::BUILDER_NAME_MARK.to_string() } else { model_name },
                                    model_class: if form.scoped { None } else { form.model_class.clone().or(record_class) },
                                    scoped: form.scoped,
                                    name_local,
                                    index_local,
                                    id_prefix: id_prefix.to_string(),
                                    builder: form.builder.clone(),
                                    // Not a stock builder's options: only an overriding builder is rebuilt from them, and they would split equal bindings.
                                    builder_options: if form.builder.is_some() { form.options.clone() } else { Vec::new() },
                                    recordless: form.recordless,
                                },
                            ));
                        }
                    }
                }
            }
        }
        if let ExprNode::Send { recv, method, block: Some(block), .. } = &*e.node
            && method.as_str() == "fields_for"
            && let ExprNode::Lambda { params, extra_params, body, .. } = &*block.node
            && extra_params.is_empty()
            && let Some(param) = params.first()
        {
            let nested = FormScope {
                model_name: Some(form_builder::BUILDER_NAME_MARK.to_string()),
                model_class: None,
                scoped: false,
                recordless: false,
                builder: None,
                options: Vec::new(),
                nested: true,
            };
            // A form's `namespace:` is its builder's, and no other's.
            let id_prefix = if recv.is_some() { id_prefix } else { "" };
            render_edges(body, own_dir, param.as_str(), &HashSet::default(), id_prefix, &nested, stems, out);
            if param.as_str() == form_param {
                return;
            }
        }
        e.node.for_each_child(&mut |c| {
            render_edges(c, own_dir, form_param, record_refs, id_prefix, form, stems, out)
        });
    }

    /// What a form scope hands the partials it renders beside its builder.
    struct FormScope {
        model_name: Option<String>,
        /// The typed model's class, unless an explicit `scope:` names the fields.
        model_class: Option<String>,
        scoped: bool,
        recordless: bool,
        builder: Option<String>,
        options: Vec<(Symbol, Literal)>,
        /// A `fields_for`'s, named when it runs.
        nested: bool,
    }

    /// Find `form_with ... do |f|` scopes and collect their render
    /// edges.
    fn seed_scopes(
        e: &Expr,
        own_dir: Option<&str>,
        stems: &PartialStems,
        overrides: &crate::det::HashMap<String, crate::det::HashSet<String>>,
        out: &mut Vec<(ViewKey, PartialFormBinding)>,
    ) {
        // `fields_for "loan[cards][0]", card do |f|` outside a form: `render_edges` binds it as it does a form's own.
        if matches!(&*e.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if method.as_str() == "fields_for") {
            let outside = FormScope { model_name: None, model_class: None, scoped: false, recordless: true, builder: None, options: Vec::new(), nested: false };
            render_edges(e, own_dir, "", &HashSet::default(), "", &outside, stems, out);
            return;
        }
        if let ExprNode::Send { recv: None, method, args, block: Some(block), .. } = &*e.node {
            if method.as_str() == "form_with" {
                if let ExprNode::Lambda { extra_params, params, body, .. } = &*block.node {
                    // A block with optional or keyword parameters is not the
                    // `|f|` scope this binds; it seeds nothing.
                    if let Some(form_param) = params.first().filter(|_| extra_params.is_empty()) {
                        let mut record_refs: HashSet<String> = HashSet::default();
                        let mut id_prefix = String::new();
                        let mut has_model = false;
                        let mut scope = FormScope { model_name: None, model_class: None, scoped: false, recordless: false, builder: None, options: Vec::new(), nested: false };
                        for arg in args {
                            if let ExprNode::Hash { entries, .. } = &*arg.node {
                                for (k, v) in entries {
                                    let ExprNode::Lit { value: Literal::Sym { value: key } } =
                                        &*k.node
                                    else {
                                        continue;
                                    };
                                    if key.as_str() != "builder"
                                        && let ExprNode::Lit { value } = &*v.node
                                    {
                                        scope.options.push((key.clone(), value.clone()));
                                    }
                                    match key.as_str() {
                                        "model" => {
                                            if !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }) {
                                                has_model = true;
                                            }
                                            // Rails' prefix is the model's `param_key`, not the reference's name (`@edit_user` → `user`).
                                            // `model: [account, article]` names the fields after its last element, as Rails does.
                                            let named = match &*v.node {
                                                ExprNode::Array { elements, .. } => elements.last().unwrap_or(v),
                                                _ => v,
                                            };
                                            if scope.model_name.is_none()
                                                && let Some(crate::ty::Ty::Class { id, .. }) = named.ty.as_ref().map(|t| t.peel_nilable())
                                            {
                                                scope.model_name = Some(crate::naming::snake_case(&id.0.as_str().replace("::", "")));
                                            }
                                            if !scope.scoped
                                                && let Some(crate::ty::Ty::Class { id, .. }) = named.ty.as_ref().map(|t| t.peel_nilable())
                                            {
                                                scope.model_class = Some(id.0.as_str().to_owned());
                                            }
                                            if let Some(r) = simple_ref(named) {
                                                record_refs.insert(r);
                                            }
                                        }
                                        "scope" => {
                                            if let Some(s) = self::form_with::str_or_sym_literal(v) {
                                                scope.model_name = Some(s);
                                                scope.model_class = None;
                                                scope.scoped = true;
                                            }
                                        }
                                        "builder" => {
                                            // Only a builder that overrides a stock field: the partial then takes the object itself.
                                            if let ExprNode::Const { path } = &*v.node {
                                                let name = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                                                scope.builder = overrides.contains_key(&name).then_some(name);
                                            }
                                        }
                                        "namespace" => {
                                            if let Some(ns) =
                                                self::form_with::str_or_sym_literal(v)
                                            {
                                                id_prefix = ns;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        scope.recordless = !has_model;
                        render_edges(
                            body,
                            own_dir,
                            form_param.as_str(),
                            &record_refs,
                            &id_prefix,
                            &scope,
                            stems,
                            out,
                        );
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| seed_scopes(c, own_dir, stems, overrides, out));
    }

    let stems = PartialStems::of(views);
    let mut edges: Vec<(ViewKey, PartialFormBinding)> = Vec::new();
    for v in views {
        let (dir, _) = split_view_name(v.name.as_str());
        let own = (!dir.is_empty()).then_some(dir);
        seed_scopes(&v.body, own, &stems, &overrides, &mut edges);
    }

    let mut out: HashMap<ViewKey, PartialFormBinding> = HashMap::default();
    let mut poisoned: HashSet<ViewKey> = HashSet::default();
    let mut pending = edges;
    // Transitive closure: a partial that just gained a binding acts as
    // a form scope for its own render calls. Conflicts poison.
    while !pending.is_empty() {
        let mut next: Vec<(ViewKey, PartialFormBinding)> = Vec::new();
        for (key, binding) in pending.drain(..) {
            if poisoned.contains(&key) {
                continue;
            }
            let mut binding = binding;
            // One caller may know the record's class where another does not: the same partial, over the same fields.
            if let Some(existing) = out.get(&key)
                && binding.name_local.is_some()
                && (existing.model_class.is_none() || binding.model_class.is_none())
                && existing.model_class != binding.model_class
            {
                let known = existing.model_class.clone().or(binding.model_class.clone());
                let had = existing.model_class.is_some();
                binding.model_class = known.clone();
                let as_known = PartialFormBinding { model_class: known, ..existing.clone() };
                // Taken again below with the class, for the partials it hands the builder on to.
                if !had && as_known == binding {
                    out.remove(&key);
                }
            }
            match out.get(&key) {
                Some(existing) if *existing != binding => {
                    poisoned.insert(key.clone());
                    out.remove(&key);
                    continue;
                }
                Some(_) => continue,
                None => {}
            }
            out.insert(key.clone(), binding.clone());
            // Re-scan the newly bound partial's body for forwarded
            // edges.
            for v in views {
                if view_key_of(v, &stems).as_ref() != Some(&key) {
                    continue;
                }
                let (dir, _) = split_view_name(v.name.as_str());
                let own = (!dir.is_empty()).then_some(dir);
                let mut refs: HashSet<String> = HashSet::default();
                refs.insert(binding.record_local.clone());
                // A forwarded partial inherits the defining form's id
                // prefix along with its builder.
                render_edges(
                    &v.body,
                    own,
                    &binding.form_local,
                    &refs,
                    &binding.id_prefix,
                    &FormScope { model_name: Some(binding.model_name.clone()), model_class: binding.model_class.clone(), scoped: binding.scoped, recordless: binding.recordless, builder: binding.builder.clone(), options: binding.builder_options.clone(), nested: false },
                    &stems,
                    &mut next,
                );
            }
        }
        pending = next;
    }
    (out, poisoned)
}

pub(crate) fn view_key(v: &View, stems: &PartialStems) -> ViewKey {
    let (dir, base) = split_view_name(v.name.as_str());
    stems.key(&camelize_path(&snake_case(dir)), base)
}

pub(crate) fn render_locals_keys(
    views: &[View],
    controllers: &[crate::dialect::Controller],
    library_classes: &[crate::dialect::LibraryClass],
    models: &[crate::dialect::Model],
) -> crate::det::HashMap<(String, String), Vec<String>> {
    use std::collections::BTreeSet;
    use crate::det::HashMap;
    use crate::lower::view::RenderPartial;
    let mut acc: HashMap<(String, String), BTreeSet<String>> = HashMap::default();

    fn is_turbo_broadcast_render(method: &str) -> bool {
        let Some(rest) = method.strip_prefix("broadcast_") else { return false };
        let rest = rest.strip_suffix("_to").unwrap_or(rest);
        let rest = rest.strip_suffix("_later").unwrap_or(rest);
        matches!(
            rest,
            "append" | "prepend" | "replace" | "update" | "before" | "after" | "action" | "render"
        )
    }

    fn collect_partial_referenced_names(e: &Expr, out: &mut crate::det::HashSet<String>) {
        match &*e.node {
            ExprNode::Var { name, .. } => {
                out.insert(name.as_str().to_string());
            }
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                out.insert(method.as_str().to_string());
            }
            ExprNode::Send { recv: Some(r), method, args, .. }
                if matches!(method.as_str(), "[]" | "fetch" | "key?" | "has_key?" | "include?")
                    && matches!(
                        &*r.node,
                        ExprNode::Var { name, .. } if name.as_str() == "local_assigns"
                    )
                    || (matches!(method.as_str(), "[]" | "fetch" | "key?" | "has_key?" | "include?")
                        && matches!(
                            &*r.node,
                            ExprNode::Send { recv: None, method: rm, args: ra, block: None, .. }
                                if rm.as_str() == "local_assigns" && ra.is_empty()
                        )) =>
            {
                if let Some(first) = args.first() {
                    match &*first.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => {
                            out.insert(value.as_str().to_string());
                        }
                        ExprNode::Lit { value: Literal::Str { value } } if !value.is_empty() => {
                            out.insert(value.clone());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| collect_partial_referenced_names(c, out));
    }

    fn record_partial_hash_locals(
        entries: &[(Expr, Expr)],
        about: Option<&str>,
        allow_layout: bool,
        only_referenced: bool,
        own_dir: Option<&str>,
        lookup_dirs: &[String],
        existing: &crate::det::HashSet<(String, String)>,
        partial_reads: &crate::det::HashMap<(String, String), crate::det::HashSet<String>>,
        stems: &PartialStems,
        acc: &mut crate::det::HashMap<(String, String), std::collections::BTreeSet<String>>,
    ) {
        let mut partial: Option<String> = None;
        let mut keys: Vec<String> = about.map(str::to_string).into_iter().collect();
        for (k, v) in entries {
            let key = match &*k.node {
                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
                _ => "",
            };
            match (key, &*v.node) {
                ("partial", ExprNode::Lit { value: Literal::Str { value } }) => {
                    partial = Some(value.clone());
                }
                ("layout", ExprNode::Lit { value: Literal::Str { value } }) if allow_layout => {
                    partial = Some(value.clone());
                }
                ("locals", ExprNode::Hash { entries: le, .. }) => {
                    for (lk, _) in le {
                        match &*lk.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => {
                                keys.push(value.as_str().to_string());
                            }
                            ExprNode::Lit { value: Literal::Str { value } } if !value.is_empty() => {
                                keys.push(value.clone());
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(p) = partial {
            let resolved = match p.rsplit_once('/') {
                Some((d, n)) => Some((d.to_string(), n.to_string())),
                None => lookup_dirs
                    .iter()
                    .find(|d| {
                        existing.contains(&(
                            camelize_path(&snake_case(d)),
                            p.trim_start_matches('_').to_string(),
                        ))
                    })
                    .or(lookup_dirs.first())
                    .cloned()
                    .or_else(|| own_dir.map(str::to_string))
                    .map(|d| (d, p.clone())),
            };
            if let Some((d, n)) = resolved {
                let key = stems.key(&camelize_path(&snake_case(&d)), &n);
                if only_referenced {
                    if let Some(reads) = partial_reads.get(&key) {
                        let used: Vec<String> =
                            keys.into_iter().filter(|k| reads.contains(k)).collect();
                        if !used.is_empty() {
                            acc.entry(key).or_default().extend(used);
                        }
                    }
                } else {
                    acc.entry(key).or_default().extend(keys);
                }
            }
        }
    }

    fn scan(
        e: &Expr,
        own_dir: Option<&str>,
        // View directories a CONTROLLER's bare partial name is looked up
        // in, own first then each ancestor's, and the partials that exist.
        lookup_dirs: &[String],
        existing: &crate::det::HashSet<(String, String)>,
        partial_reads: &crate::det::HashMap<(String, String), crate::det::HashSet<String>>,
        stems: &PartialStems,
        // The model whose body this is, which a broadcast with no receiver is about.
        owner: Option<&str>,
        acc: &mut crate::det::HashMap<(String, String), std::collections::BTreeSet<String>>,
    ) {
        // `render turbo_stream: turbo_stream.update("flash", partial:
        // "flash", locals: {…})` and `broadcast_replace_later_to(stream,
        // partial: "loops/panel_signal", locals: { container: self })` —
        // both carry a `partial:` + `locals:` hash that declares the
        // target partial's interface just as a direct `render` does.
        if let ExprNode::Send { recv, method, args, block: None, .. } = &*e.node {
            let is_turbo_builder = recv.as_ref().is_some_and(|recv| {
                let builder = match &*recv.node {
                    ExprNode::Send { recv: None, method, args, block: None, .. } => {
                        method.as_str() == "turbo_stream" && args.is_empty()
                    }
                    ExprNode::Var { name, .. } => name.as_str() == "turbo_stream",
                    _ => false,
                };
                builder
                    && matches!(
                        method.as_str(),
                        "append" | "prepend" | "replace" | "update" | "before" | "after"
                    )
            });
            let is_broadcast = is_turbo_broadcast_render(method.as_str());
            let is_receiver_render = recv.is_some()
                && matches!(method.as_str(), "render" | "render_to_string");
            // turbo-rails gives a broadcast's partial the record under its model's name, whatever `locals:` says.
            let about = is_broadcast.then(|| match recv {
                None => owner,
                Some(r) if matches!(&*r.node, ExprNode::SelfRef) => owner,
                Some(r) => match (r.ty.as_ref().map(crate::ty::Ty::peel_nilable), &*r.node) {
                    (Some(crate::ty::Ty::Class { id, .. }), _) => Some(id.0.as_str()),
                    // No type tells its class, so by its name, as `broadcast_calls::records` asks it.
                    (_, ExprNode::Var { name, .. } | ExprNode::Ivar { name }) if crate::lower::broadcast_calls::records::untyped(r) => {
                        Some(name.as_str())
                    }
                    _ => None,
                },
            });
            let about = about.flatten().map(|name| snake_case(crate::naming::demodulize(name)));
            if is_turbo_builder || is_broadcast || is_receiver_render {
                for a in args.iter() {
                    if let ExprNode::Hash { entries, .. } = &*a.node {
                        record_partial_hash_locals(
                            entries,
                            about.as_deref(),
                            is_receiver_render,
                            !is_turbo_builder,
                            own_dir,
                            lookup_dirs,
                            existing,
                            partial_reads,
                            stems,
                            acc,
                        );
                    }
                }
            }
        }
        if let ExprNode::Send { recv: None, method, args, block, .. } = &*e.node {
            if (method.as_str() == "render" || method.as_str() == "render_to_string")
                && !args.is_empty()
            {
                // A block render hands a partial that keeps its record its body by name (`YIELD_BODY`).
                let block_key = block.is_some().then(|| YIELD_BODY.to_string());
                if let ExprNode::Hash { entries, kwargs: true } = &*args[0].node {
                    let mut partial: Option<String> = None;
                    let mut keys: Vec<String> = block_key.into_iter().collect();
                    for (k, v) in entries {
                        let key = match &*k.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                            _ => "",
                        };
                        match key {
                            // `layout:` is the same shape as `partial:` —
                            // a path plus an optional `locals:` — and its
                            // block-form call site declares the layout
                            // partial's interface just as much.
                            "partial" | "layout" => {
                                if let ExprNode::Lit { value: Literal::Str { value } } = &*v.node {
                                    partial = Some(value.clone());
                                }
                            }
                            "locals" => {
                                if let ExprNode::Hash { entries: le, .. } = &*v.node {
                                    for (lk, _) in le {
                                        if let ExprNode::Lit {
                                            value: Literal::Sym { value },
                                        } = &*lk.node
                                        {
                                            keys.push(value.as_str().to_string());
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    // A view's own directory, or the one a controller's bare name is found in.
                    let from = |p: &str| {
                        let stem = p.trim_start_matches('_');
                        own_dir.or_else(|| {
                            lookup_dirs
                                .iter()
                                .map(String::as_str)
                                .find(|d| existing.contains(&(camelize_path(&snake_case(d)), stem.to_string())))
                        })
                    };
                    if let Some(key) =
                        partial.and_then(|p| partial_name_to_key_from(&p, from(&p), stems))
                    {
                        acc.entry(key).or_default().extend(keys);
                    }
                } else if let ExprNode::Lit { value: Literal::Str { value: pname } } =
                    &*args[0].node
                {
                    // Shorthand `render "message", message: m, is_unread: b`
                    // — partial name as a string literal, locals as the
                    // trailing kwargs hash. The call-site lowering has
                    // always parsed this form; only matching the
                    // `partial:`-keyword form here left shorthand locals
                    // out of the def signature, so the partial's body
                    // read them as unbound frees (lobsters inbox
                    // partials — an AOT compile stop).
                    let mut keys: Vec<String> = block_key.into_iter().collect();
                    if let Some(h) = args.get(1) {
                        if let ExprNode::Hash { entries, kwargs: true } = &*h.node {
                            for (lk, _) in entries {
                                if let ExprNode::Lit { value: Literal::Sym { value } } =
                                    &*lk.node
                                {
                                    keys.push(value.as_str().to_string());
                                }
                            }
                        }
                    }
                    if let Some(key) = (!keys.is_empty())
                        .then(|| partial_name_to_key_from(pname, own_dir, stems))
                        .flatten()
                    {
                        acc.entry(key).or_default().extend(keys);
                    }
                } else if let Some(dir) = own_dir
                    && let Some(rp) = crate::lower::view::classify_render_partial(
                        None,
                        method.as_str(),
                        args,
                        None,
                        &|_| true,
                        &|_| false,
                    )
                    && let RenderPartial::Collection { locals: Some(locals), .. }
                    | RenderPartial::Record { locals: Some(locals), .. }
                    | RenderPartial::Association { locals: Some(locals), .. }
                    | RenderPartial::TypedCollection { locals: Some(locals), .. }
                    | RenderPartial::TypedRecord { locals: Some(locals), .. } = &rp
                    && let Some(key) = render_partial_key(&rp, dir, stems)
                {
                    // `render @posts, flag: false` — the object form's
                    // hash is its partial's locals, so its keys are the
                    // partial's interface as an explicit `locals:` is.
                    // Views only: a controller's `render @post` is not a
                    // partial render.
                    let keys = locals.iter().filter_map(|(lk, _)| match &*lk.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
                        _ => None,
                    });
                    acc.entry(key).or_default().extend(keys);
                }
            }
        }
        e.node.for_each_child(&mut |c| scan(c, own_dir, lookup_dirs, existing, partial_reads, stems, owner, acc));
    }

    let stems = PartialStems::of(views);
    let existing: crate::det::HashSet<(String, String)> = views
        .iter()
        .filter_map(|v| {
            let (dir, base) = split_view_name(v.name.as_str());
            (!dir.is_empty() && base.starts_with('_')).then(|| {
                (camelize_path(&snake_case(dir)), base.trim_start_matches('_').to_string())
            })
        })
        .collect();
    let mut partial_reads: HashMap<(String, String), crate::det::HashSet<String>> = HashMap::default();
    for v in views {
        let (dir, base) = split_view_name(v.name.as_str());
        if !dir.is_empty() && base.starts_with('_') {
            let key = stems.key(&camelize_path(&snake_case(dir)), base);
            collect_partial_referenced_names(&v.body, partial_reads.entry(key).or_default());
        }
    }
    for v in views {
        let (dir, _) = split_view_name(v.name.as_str());
        let own = (!dir.is_empty()).then_some(dir);
        let dirs: Vec<String> = own.map(str::to_string).into_iter().collect();
        scan(&v.body, own, &dirs, &existing, &partial_reads, &stems, None, &mut acc);
    }
    // A controller's BARE partial name in a turbo_stream builder is looked
    // up in its own view directory, then each ancestor's, as Rails does.
    for c in controllers {
        let mut dirs: Vec<String> = Vec::new();
        let mut cur = Some(c);
        let mut hops = 0;
        while let Some(ctrl) = cur {
            if let Some(stem) = ctrl.name.0.as_str().strip_suffix("Controller") {
                if !stem.is_empty() {
                    dirs.push(crate::naming::underscore(stem));
                }
            }
            hops += 1;
            cur = ctrl
                .parent
                .as_ref()
                .and_then(|p| controllers.iter().find(|o| &o.name == p))
                .filter(|_| hops < 8);
        }
        for a in c.actions() {
            scan(&a.body, None, &dirs, &existing, &partial_reads, &stems, None, &mut acc);
        }
        for m in c.class_methods() {
            scan(&m.body, None, &dirs, &existing, &partial_reads, &stems, None, &mut acc);
        }
    }
    for lc in library_classes {
        let outer = lc.name.0.as_str().split("::").next().unwrap_or_default();
        let owner = models.iter().map(|m| m.name.0.as_str()).find(|m| lc.is_module && *m == outer);
        for m in lc.methods() {
            scan(&m.body, None, &[], &existing, &partial_reads, &stems, owner, &mut acc);
        }
    }
    for m in models {
        for method in m.methods() {
            scan(&method.body, None, &[], &existing, &partial_reads, &stems, Some(m.name.0.as_str()), &mut acc);
        }
        for item in &m.body {
            if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item {
                scan(expr, None, &[], &existing, &partial_reads, &stems, Some(m.name.0.as_str()), &mut acc);
            }
        }
    }
    for v in views.iter().filter(|v| !v.broadcast_locals.is_empty()) {
        acc.entry(view_key(v, &stems)).or_default().extend(v.broadcast_locals.iter().cloned());
    }
    // A form-builder local is NOT interface: the bound partial inlines
    // every `f.*` call at compile time, so neither the nil-default
    // param nor the call-site arg should exist (the arg would be a
    // NameError — no FormBuilder object is ever constructed).
    for (key, binding) in partial_form_bindings(views, library_classes).into_iter().filter(|(_, b)| b.builder.is_none()) {
        if let Some(set) = acc.get_mut(&key) {
            set.remove(&binding.form_local);
        }
    }
    acc.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect()
}

/// The convention partials whose record param also stands for the ivar
/// named like it (`post` for `@post` in `posts/_summary`). Rails keeps
/// the two apart; here they share one param, which is right only while
/// every render hands the partial no record, so the param can carry the
/// caller's ivar (`caller_record_ivar`). Any other site that names the
/// partial (`render "outer", post: other`, `object:`, `collection:`, a
/// turbo stream's `partial:`, a controller's or a helper's render, a
/// dynamic render's pooled entry whose `locals:` name the record) or
/// an object render (`render @posts` into `posts/_post`) leaves it out,
/// as does a body that reads the record as a local too
/// (`local_assigns[:post]`, `partial_local_names`), and such a partial
/// takes the ivar as a param of its own
/// (`view_ivar_locals`). Sites are matched by the partial's base name,
/// so a doubtful one only ever leaves a partial out.
pub(crate) fn ivar_record_partials(
    views: &[View],
    controllers: &[crate::dialect::Controller],
    library_classes: &[crate::dialect::LibraryClass],
) -> crate::det::HashSet<ViewKey> {
    use crate::lower::view::RenderPartial;

    fn scan(e: &Expr, own_dir: Option<&str>, out: &mut crate::det::HashSet<String>) {
        e.node.for_each_child(&mut |c| scan(c, own_dir, out));
        let ExprNode::Send { recv, method, args, block, .. } = &*e.node else { return };
        let str_of = |e: &Expr| match &*e.node {
            ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
            _ => None,
        };
        let mut named: Vec<String> = Vec::new();
        if recv.is_none() && matches!(method.as_str(), "render" | "render_to_string") {
            named.extend(args.first().and_then(str_of));
        }
        for arg in args {
            if let ExprNode::Hash { entries, .. } = &*arg.node {
                named.extend(entries.iter().filter_map(|(k, v)| match &*k.node {
                    ExprNode::Lit { value: Literal::Sym { value } }
                        if matches!(value.as_str(), "partial" | "layout") =>
                    {
                        str_of(v)
                    }
                    _ => None,
                }));
            }
        }
        if named.is_empty() {
            return;
        }
        let hands_no_record = own_dir.is_some_and(|dir| {
            match crate::lower::view::classify_render_partial(
                recv.as_ref(),
                method.as_str(),
                args,
                block.as_ref(),
                &|_| true,
                &|_| false,
            ) {
                // Bound as `named_partial_call_with_record` binds it.
                Some(RenderPartial::Named { partial, arg, locals, object, .. }) => {
                    let target_dir = partial.rsplit_once('/').map_or(dir, |(d, _)| d);
                    let module_camel = camelize_path(&snake_case(target_dir));
                    let record = singularize(&snake_case(last_segment(&module_camel)));
                    match locals {
                        // The explicit object binds as the record
                        // (`named_partial_object_call`).
                        Some(_) if object.is_some() => false,
                        Some(entries) => !entries.iter().any(|(k, _)| {
                            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                                if value.as_str() == record)
                        }),
                        None => arg.is_none(),
                    }
                }
                _ => false,
            }
        });
        if !hands_no_record {
            out.extend(named.iter().map(|p| {
                p.rsplit('/').next().unwrap_or(p).trim_start_matches('_').to_string()
            }));
        }
    }

    let mut bound = crate::det::HashSet::default();
    for v in views {
        let (dir, _) = split_view_name(v.name.as_str());
        scan(&v.body, (!dir.is_empty()).then_some(dir), &mut bound);
    }
    for c in controllers {
        for a in c.actions() {
            scan(&a.body, None, &mut bound);
        }
    }
    // A pooled entry (`@slot = {partial: "summary", locals: {post: x}}`)
    // hands the record its `locals:` names, as a `render` would.
    for ((dir, _), entries) in dynamic_partial_pools(controllers) {
        for entry in entries {
            let (target_dir, base) =
                entry.name.rsplit_once('/').unwrap_or((dir.as_str(), entry.name.as_str()));
            let record = singularize(&snake_case(last_segment(&camelize_path(&snake_case(target_dir)))));
            if entry.locals.iter().any(|(k, _)| k.as_str() == record) {
                bound.insert(base.trim_start_matches('_').to_string());
            }
        }
    }
    for lc in library_classes {
        for m in lc.methods() {
            scan(&m.body, None, &mut bound);
        }
    }
    let stems = PartialStems::of(views);
    let (collection_locals, _) = collection_element_locals_from_views(views, &stems);
    views
        .iter()
        .filter(|v| v.strict_locals.is_none())
        .filter_map(|v| {
            let (dir, base) = split_view_name(v.name.as_str());
            let name = base.strip_prefix('_').filter(|_| !dir.is_empty())?;
            let record = effective_record_arg(v, &collection_locals, &[], &stems);
            let key = stems.key(&camelize_path(&snake_case(dir)), base);
            let reads_record = partial_local_names(v, &record, &[]).contains(&record)
                || view_assigned_or_bound_locals(&v.body).iter().any(|n| n == &record);
            (name != record && !bound.contains(name) && !reads_record).then_some(key)
        })
        .collect()
}

/// Per-PARTIAL call contract for CONTROLLER-side partial renders
/// (`render partial: "commentbox", locals: {comment: c}` inside an
/// action). Mirrors the partial def-site parameter order exactly:
/// record (singular of the partial's dir), then the render-tree closure
/// ivars (minus a record-named one), then the trailing nil-default
/// extras. The controller rewrite passes the locals value for the
/// record, `@<name>` for each closure ivar (never a same-named local),
/// and locals-or-nil for extras.
#[derive(Clone, Debug)]
pub struct PartialCallContract {
    /// The partial's method — its stem, unless a template beside it
    /// already answers to that (see [`PartialStems`]).
    pub method: Symbol,
    pub record: String,
    /// The ivar the record param stands for, when the partial reads one
    /// named like it (`@post` in `posts/_summary`). A render that hands
    /// no record passes the caller's `@<ivar>` there, as Rails shares it.
    pub record_ivar: Option<String>,
    pub closure: Vec<String>,
    pub extras: Vec<String>,
    /// A strict-locals partial (`<%# locals: (…) -%>`) takes its
    /// non-record locals as KEYWORD params (see the strict-locals
    /// override in the view lowering), not trailing positionals.
    pub keyword_extras: bool,
    /// The keyword locals a strict-locals partial declares itself, whose
    /// header default stands when a caller omits them.
    pub declared: Vec<String>,
    /// Whether the partial declares trailing `**kwrest` (`<%# locals: (..., **attrs) %>`).
    pub has_kwrest: bool,
    /// Compile-time stripped `form_local`, if any, excluded from `**kwrest` forwarding.
    pub stripped_form_local: Option<String>,
}

impl PartialCallContract {
    /// The call's trailing arguments for `extras`.
    ///
    /// `locals_lookup` is the render's `locals:` hash; `param_lookup` is
    /// the enclosing method's params. Positional partials take every
    /// extra up to the last bound one (nil filling the gaps); a
    /// strict-locals partial takes just the bound ones, by name (plus any
    /// extra caller locals when `has_kwrest` is true).
    ///
    /// The first two extras are the flash pair (possibly renamed). When
    /// `caller_flash` is `Some`, those slots bind by **position**: an
    /// explicit `locals:` value under the slot's name still wins
    /// (`local_key_of`), then the caller's flash param for that slot —
    /// not a same-named ivar local that name lookup would prefer after
    /// rename.
    pub fn extras_args(
        &self,
        locals_lookup: impl Fn(&str) -> Option<Expr>,
        param_lookup: impl Fn(&str) -> Option<Expr>,
        all_locals: Option<&[(Symbol, Expr)]>,
        caller_flash: Option<&[String; 2]>,
        nil: impl Fn() -> Expr,
        span: crate::span::Span,
    ) -> Vec<Expr> {
        let bound: Vec<Option<Expr>> = self
            .extras
            .iter()
            .enumerate()
            .map(|(i, n)| {
                if let Some(target) = local_presence_target(n) {
                    return locals_lookup(target).map(|_| {
                        Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } })
                    });
                }
                if self.keyword_extras && !self.declared.iter().any(|d| d == n) {
                    // Injected request-context keyword (not user-declared): only bind from
                    // caller's request context, never from caller-passed `locals:`.
                    return param_lookup(n);
                }
                let key = if self.keyword_extras { n.as_str() } else { local_key_of(&self.extras, n) };
                if let (Some(flash), true) = (caller_flash, i < 2) {
                    locals_lookup(key).or_else(|| param_lookup(&flash[i]))
                } else {
                    locals_lookup(key).or_else(|| param_lookup(n))
                }
            })
            .collect();
        if self.keyword_extras {
            let mut entries: Vec<(Expr, Expr)> = self
                .extras
                .iter()
                .zip(bound)
                .filter_map(|(n, b)| {
                    let key = Expr::new(
                        span,
                        ExprNode::Lit { value: Literal::Sym { value: Symbol::from(n.as_str()) } },
                    );
                    b.map(|v| (key, v))
                })
                .collect();
            if self.has_kwrest
                && let Some(all) = all_locals
            {
                for (k, v) in all {
                    let ks = k.as_str();
                    if ks == self.record
                        || self.extras.iter().any(|e| e == ks)
                        || ks == SYNTH_KWREST_REC
                        || ks == YIELD_BODY
                        || self.stripped_form_local.as_deref() == Some(ks)
                    {
                        continue;
                    }
                    if let Some((_, prev)) = entries.iter_mut().find(|(ek, _)| {
                        matches!(&*ek.node, ExprNode::Lit { value: Literal::Sym { value } } if value == k)
                    }) {
                        *prev = v.clone();
                    } else {
                        let key = Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: k.clone() } });
                        entries.push((key, v.clone()));
                    }
                }
            }
            if entries.is_empty() {
                return Vec::new();
            }
            return vec![Expr::new(span, ExprNode::Hash { entries, kwargs: true })];
        }
        let Some(last) = bound.iter().rposition(|b| b.is_some()) else { return Vec::new() };
        self.extras
            .iter()
            .zip(bound)
            .take(last + 1)
            .map(|(n, b)| {
                b.unwrap_or_else(|| {
                    if local_presence_target(n).is_some() {
                        Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: false } })
                    } else {
                        nil()
                    }
                })
            })
            .collect()
    }
}

pub(crate) fn partial_call_contracts(
    views: &[View],
    controllers: &[crate::dialect::Controller],
    library_classes: &[crate::dialect::LibraryClass],
    models: &[crate::dialect::Model],
) -> crate::det::HashMap<(String, String), PartialCallContract> {
    let closures = view_ivar_closures(views, controllers);
    let keys_map = render_locals_keys(views, controllers, library_classes, models);
    let stems = PartialStems::of(views);
    // Same record derivation as `build_library_class` / `partial_extras_map`
    // so `flash_locals` sees one handed name across def and callers.
    let (collection_locals, _) = collection_element_locals_from_views(views, &stems);
    let ivar_records = ivar_record_partials(views, controllers, library_classes);
    let request_context = request_context_views(views);
    let form_bindings = partial_form_bindings(views, library_classes);
    let mut out = crate::det::HashMap::default();
    for view in views {
        let (dir, base) = split_view_name(view.name.as_str());
        if dir.is_empty() || !base.starts_with('_') {
            continue;
        }
        let module = camelize_path(&snake_case(dir));
        let key = stems.key(&module, base);
        let method = crate::lower::view::view_method_name(&key.1);
        // Contracts are looked up by the name a render spells, which is
        // all a controller-side call site has.
        let spelled = (module, base.trim_start_matches('_').to_string());
        // Strict locals declare the whole contract: the first local is
        // the positional record, the rest are keywords.
        let form_local = form_bindings.get(&key).filter(|b| b.builder.is_none()).map(|b| b.form_local.as_str());
        if let Some(sl) = view.strict_locals.as_ref().filter(|sl| {
            view.strict_kwrest.is_some() || sl.iter().any(|p| Some(p.name.as_str()) != form_local)
        }) {
            // Not the declared form local: the def drops it (`strict_without_form`), so a caller passing it would hand over an unknown keyword.
            let mut declared: Vec<String> = sl
                .iter()
                .map(|p| p.name.as_str().to_string())
                .filter(|n| Some(n.as_str()) != form_local)
                .collect();
            if declared.is_empty() && view.strict_kwrest.is_some() {
                declared.push(SYNTH_KWREST_REC.to_string());
            }
            let closure: Vec<String> = closures
                .get(&key)
                .map(|ivs| ivs.iter().map(|s| s.as_str().to_string()).collect())
                .unwrap_or_default();
            out.insert(
                spelled,
                PartialCallContract {
                    method,
                    record: declared[0].clone(),
                    record_ivar: None,
                    closure,
                    // The request-context keywords the def adds (`request_context_views`).
                    extras: declared[1..]
                        .iter()
                        .cloned()
                        .chain(
                            ["action_name", "controller_name", "path_parameters"]
                                .into_iter()
                                .filter(|n| request_context.contains(view.name.as_str()) && !declared.iter().any(|d| d == n))
                                .map(str::to_string),
                        )
                        .collect(),
                    keyword_extras: true,
                    declared: declared[1..].to_vec(),
                    has_kwrest: view.strict_kwrest.is_some(),
                    stripped_form_local: form_local.map(str::to_string),
                },
            );
            continue;
        }
        let record = effective_record_arg(view, &collection_locals, &[], &stems);
        let closure_raw: Vec<Symbol> = closures.get(&key).cloned().unwrap_or_default();
        let keys = keys_map.get(&key).map(Vec::as_slice);
        let ivar_locals =
            view_ivar_locals(view, &closure_raw, &locals_apart_from_ivars(view, &key, &record, &ivar_records, keys));
        let (_rewritten, mut extras) = rewritten_extras(view, &ivar_locals, &record, keys, request_context.contains(view.name.as_str()));
        // The def side names each closure param by `ivar_locals` and
        // skips the one the record covers. The caller passes `@<ivar>`
        // for the rest, so the contract keeps the RAW ivar name: the
        // local (`class__`) is the partial's own spelling.
        let (closure, closure_locals): (Vec<String>, Vec<String>) = closure_raw
            .iter()
            .map(|s| (s.as_str().to_string(), ivar_local(&ivar_locals, s.as_str())))
            .filter(|(_, local)| local != &record)
            .unzip();
        let record_ivar = closure_raw
            .iter()
            .find(|s| ivar_local(&ivar_locals, s.as_str()) == record)
            .map(|s| s.as_str().to_string());
        if let Some(keys) = keys_map.get(&key) {
            for k in keys {
                if crate::naming::safe_local(k) != record && !extras.contains(k) {
                    extras.push(k.clone());
                }
            }
        }
        drop_closure_names(&mut extras, &closure_locals);
        if let Some(fl) = form_local {
            extras.retain(|k| k != fl);
        }
        append_local_assigns_presence_extras(&mut extras, &view.body);
        out.insert(
            spelled,
            PartialCallContract {
                method,
                record,
                record_ivar,
                closure,
                extras,
                keyword_extras: false,
                declared: Vec::new(),
                has_kwrest: false,
                stripped_form_local: None,
            },
        );
    }
    out
}

/// The default a template's `locals:` header gives `name`, unless it is nil, which an omitted local already is. `None`
/// too for one that reads more than the locals declared before it, which `refused_template_defaults` reports.
fn strict_local_default<'v>(view: &'v View, name: &str) -> Option<&'v Expr> {
    let declared = view.strict_locals.as_ref()?;
    let at = declared.iter().position(|p| p.name.as_str() == name)?;
    declared[at].default.as_ref().filter(|d| {
        !matches!(&*d.node, ExprNode::Lit { value: Literal::Nil }) && reads_only_locals(d, &declared[..at])
    })
}

/// Whether `expr` is settled by literals, constants, folded `I18n` expressions
/// (which introduce local temps, `case`, `begin`, and `raw(...)`), and `locals`.
/// Not an instance variable, a helper, `local_assigns` or a render:
/// what a view needs from its controller is collected from its body, where a default does not stand.
fn reads_only_locals(expr: &Expr, locals: &[Param]) -> bool {
    let mut assigned: crate::det::HashSet<Symbol> = Default::default();
    reads_only_locals_inner(expr, locals, &mut assigned)
}

fn reads_only_locals_inner(
    expr: &Expr,
    locals: &[Param],
    assigned: &mut crate::det::HashSet<Symbol>,
) -> bool {
    let is_known = |name: &Symbol| locals.iter().any(|p| p.name == *name) || assigned.contains(name);
    match &*expr.node {
        ExprNode::Var { name, .. } => is_known(name),
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            if args.is_empty() && is_known(method) {
                true
            } else if method.as_str() == "raw" && args.len() == 1 {
                reads_only_locals_inner(&args[0], locals, assigned)
            } else {
                false
            }
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            if !reads_only_locals_inner(value, locals, assigned) {
                return false;
            }
            assigned.insert(name.clone());
            true
        }
        ExprNode::Seq { exprs } => {
            exprs.iter().all(|e| reads_only_locals_inner(e, locals, assigned))
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. }
            if rescues.is_empty() && else_branch.is_none() && ensure.is_none() =>
        {
            reads_only_locals_inner(body, locals, assigned)
        }
        ExprNode::Case { scrutinee, arms } => {
            reads_only_locals_inner(scrutinee, locals, assigned)
                && arms.iter().all(|arm| {
                    pattern_reads_only_locals(&arm.pattern, locals, assigned)
                        && arm.guard.as_ref().is_none_or(|g| reads_only_locals_inner(g, locals, assigned))
                        && reads_only_locals_inner(&arm.body, locals, assigned)
                })
        }
        ExprNode::Send { recv: Some(_), block: None, .. }
        | ExprNode::Const { .. }
        | ExprNode::Lit { .. }
        | ExprNode::StringInterp { .. }
        | ExprNode::Array { .. }
        | ExprNode::Hash { .. }
        | ExprNode::BoolOp { .. }
        | ExprNode::If { .. } => {
            let mut all = true;
            expr.node.for_each_child(&mut |c| {
                all = all && reads_only_locals_inner(c, locals, assigned);
            });
            all
        }
        _ => false,
    }
}

fn pattern_reads_only_locals(
    pattern: &crate::expr::Pattern,
    locals: &[Param],
    assigned: &mut crate::det::HashSet<Symbol>,
) -> bool {
    match pattern {
        crate::expr::Pattern::Wildcard | crate::expr::Pattern::Lit { .. } => true,
        crate::expr::Pattern::Bind { name } => {
            assigned.insert(name.clone());
            true
        }
        crate::expr::Pattern::Array { elems, rest } => {
            if !elems.iter().all(|p| pattern_reads_only_locals(p, locals, assigned)) {
                return false;
            }
            if let Some(r) = rest {
                assigned.insert(r.clone());
            }
            true
        }
        crate::expr::Pattern::Record { fields, .. } => {
            fields.iter().all(|(_, p)| pattern_reads_only_locals(p, locals, assigned))
        }
        crate::expr::Pattern::Expr { expr } => reads_only_locals_inner(expr, locals, assigned),
    }
}

/// Reported, not dropped: an omitted local read nil where Rails shows the default.
fn refused_template_defaults(view: &View) {
    for param in view.strict_locals.iter().flatten() {
        let Some(default) = param.default.as_ref().filter(|d| !matches!(&*d.node, ExprNode::Lit { value: Literal::Nil })) else { continue };
        if strict_local_default(view, param.name.as_str()).is_some() {
            continue;
        }
        let mut diagnostic = crate::lower::residue_diagnostic(
            "view_to_library",
            "template-local-default",
            // Not the default's: the header is parsed on its own, and its spans name no file.
            view.body.span,
            "template local default not lowered",
            format!(
                "the default of `{}` in the `locals:` header of `{}` reads more than literals and the locals declared before it",
                param.name.as_str(),
                view.name.as_str()
            ),
        );
        diagnostic.severity = crate::diagnostic::Severity::Error;
        crate::emit::diagnostics::push(diagnostic);
    }
}

/// Collect sorted `locals:` keys for non-partial, non-layout templates from
/// both `<%# locals: (...) %>` declarations on the template and controller
/// `render` / `render_to_string` call sites (`render template: "dir/stem",
/// locals: { ... }`, `render action: :stem, locals: { ... }`, `render :stem,
/// locals: { ... }`, `render "dir/stem", locals: { ... }`).
fn action_template_locals_keys(
    views: &[View],
    controllers: &[crate::dialect::Controller],
) -> crate::det::HashMap<(String, String), Vec<String>> {
    use std::collections::BTreeSet;
    let mut acc: crate::det::HashMap<(String, String), BTreeSet<String>> =
        crate::det::HashMap::default();
    let mut existing_views: crate::det::HashSet<(String, String)> =
        crate::det::HashSet::default();

    for v in views {
        let (dir, base) = split_view_name(v.name.as_str());
        if is_layout_dir(dir, false) || base.starts_with('_') {
            continue;
        }
        if !crate::lower::view::lowers_through_view_path(v) && !v.jbuilder {
            continue;
        }
        let module = if dir.is_empty() {
            String::new()
        } else {
            camelize_path(&snake_case(dir))
        };
        let stem = if v.format.as_str() == "html" {
            base.to_string()
        } else {
            format!("{base}_{}", v.format.as_str())
        };
        existing_views.insert((module.clone(), stem.clone()));
        if !v.jbuilder
            && let Some(sl) = &v.strict_locals
        {
            let entry = acc.entry((module, stem)).or_default();
            for p in sl {
                if !p.name.as_str().is_empty() {
                    entry.insert(p.name.as_str().to_string());
                }
            }
        }
    }

    fn format_qualified_stem(
        module: &str,
        base: &str,
        format_opt: Option<&str>,
        existing_views: &crate::det::HashSet<(String, String)>,
    ) -> String {
        match format_opt {
            None | Some("html") => base.to_string(),
            Some(fmt) if matches!(fmt, "css" | "rss" | "atom" | "xml") => {
                let qualified = format!("{base}_{fmt}");
                if existing_views.contains(&(module.to_string(), qualified.clone())) {
                    qualified
                } else {
                    base.to_string()
                }
            }
            Some(fmt) => format!("{base}_{fmt}"),
        }
    }

    fn visit_kwarg_entries(expr: &Expr, f: &mut impl FnMut(&[(Expr, Expr)])) {
        fn walk_merge(expr: &Expr, f: &mut impl FnMut(&[(Expr, Expr)])) {
            match &*expr.node {
                ExprNode::Hash { entries, .. } => f(entries),
                ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                    if method.as_str() == "merge" && args.len() == 1 =>
                {
                    walk_merge(recv, f);
                    walk_merge(&args[0], f);
                }
                _ => {}
            }
        }
        match &*expr.node {
            ExprNode::Hash { entries, kwargs: true }
            | ExprNode::ForwardKeywordsWithPairs { entries } => f(entries),
            ExprNode::KeywordSplat { value } => walk_merge(value, f),
            _ if expr.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 => walk_merge(expr, f),
            _ => {}
        }
    }

    fn extract_formats_from_expr(expr: &Expr) -> Option<Vec<String>> {
        let mut last: Option<Vec<String>> = None;
        visit_kwarg_entries(expr, &mut |entries| {
            for (k, v) in entries {
                if matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "format" | "formats")) {
                    match &*v.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => {
                            last = Some(vec![value.as_str().to_string()]);
                        }
                        ExprNode::Lit { value: Literal::Str { value } } => {
                            last = Some(vec![value.clone()]);
                        }
                        ExprNode::Array { elements, .. } if !elements.is_empty() => {
                            let mut fmts = Vec::with_capacity(elements.len());
                            let mut all_lit = true;
                            for el in elements {
                                match &*el.node {
                                    ExprNode::Lit { value: Literal::Sym { value } } => {
                                        fmts.push(value.as_str().to_string());
                                    }
                                    ExprNode::Lit { value: Literal::Str { value } } => {
                                        fmts.push(value.clone());
                                    }
                                    _ => {
                                        all_lit = false;
                                        break;
                                    }
                                }
                            }
                            if all_lit {
                                last = Some(fmts);
                            }
                        }
                        _ => {}
                    }
                }
            }
        });
        last
    }

    fn resolve_targets_for_formats(
        target: &str,
        formats_opt: Option<&[String]>,
        fallback_format: Option<&str>,
        own_module: Option<&str>,
        inheritor_modules: &[String],
        allow_root_fallback: bool,
        existing_views: &crate::det::HashSet<(String, String)>,
    ) -> Vec<(String, String)> {
        if let Some(fmts) = formats_opt {
            if fmts.len() == 1 {
                return resolve_targets(
                    target,
                    Some(fmts[0].as_str()),
                    own_module,
                    inheritor_modules,
                    allow_root_fallback,
                    existing_views,
                );
            }
            for fmt in fmts {
                let candidates = resolve_targets(
                    target,
                    Some(fmt.as_str()),
                    own_module,
                    inheritor_modules,
                    allow_root_fallback,
                    existing_views,
                );
                if candidates.iter().any(|k| existing_views.contains(k)) {
                    return candidates;
                }
            }
            return resolve_targets(
                target,
                fmts.first().map(String::as_str),
                own_module,
                inheritor_modules,
                allow_root_fallback,
                existing_views,
            );
        }
        resolve_targets(
            target,
            fallback_format,
            own_module,
            inheritor_modules,
            allow_root_fallback,
            existing_views,
        )
    }

    fn resolve_targets(
        target: &str,
        format_opt: Option<&str>,
        own_module: Option<&str>,
        inheritor_modules: &[String],
        allow_root_fallback: bool,
        existing_views: &crate::det::HashSet<(String, String)>,
    ) -> Vec<(String, String)> {
        let allow_json_only = matches!(format_opt, None | Some("html"));
        if let Some((dir, stem)) = target.rsplit_once('/') {
            if stem.starts_with('_') {
                return Vec::new();
            }
            let module = camelize_path(&snake_case(dir));
            let qstem = format_qualified_stem(&module, stem, format_opt, existing_views);
            let primary = (module.clone(), qstem);
            if existing_views.contains(&primary) {
                return vec![primary];
            }
            if allow_json_only {
                let json_key = (module, format!("{stem}_json"));
                if existing_views.contains(&json_key) {
                    return vec![json_key];
                }
            }
            vec![primary]
        } else if target.starts_with('_') {
            Vec::new()
        } else {
            let own_mod = own_module.unwrap_or("").to_string();
            let scoped_stem = format_qualified_stem(&own_mod, target, format_opt, existing_views);
            let scoped = (own_mod.clone(), scoped_stem.clone());
            if existing_views.contains(&scoped) {
                return vec![scoped];
            }
            if allow_root_fallback && !own_mod.is_empty() {
                let root_stem = format_qualified_stem("", target, format_opt, existing_views);
                let root = (String::new(), root_stem);
                if existing_views.contains(&root) {
                    return vec![root];
                }
            }
            if allow_json_only {
                let own_json = (own_mod.clone(), format!("{target}_json"));
                if existing_views.contains(&own_json) {
                    return vec![own_json];
                }
            }
            if !inheritor_modules.is_empty() {
                let mut matched: Vec<(String, String)> = Vec::new();
                for inh in inheritor_modules {
                    let inh_stem = format_qualified_stem(inh, target, format_opt, existing_views);
                    let key = (inh.clone(), inh_stem);
                    if existing_views.contains(&key) && !matched.contains(&key) {
                        matched.push(key);
                    }
                }
                if !matched.is_empty() {
                    return matched;
                }
                if allow_json_only {
                    for inh in inheritor_modules {
                        let key = (inh.clone(), format!("{target}_json"));
                        if existing_views.contains(&key) && !matched.contains(&key) {
                            matched.push(key);
                        }
                    }
                    if !matched.is_empty() {
                        return matched;
                    }
                }
            }
            vec![scoped]
        }
    }

    fn extract_locals_from_expr(expr: &Expr) -> Vec<String> {
        let mut keys = Vec::new();
        visit_kwarg_entries(expr, &mut |entries| {
            for (k, v) in entries {
                if matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "locals") {
                    // Outer `locals:` is last-wins in Ruby kwargs / `.merge`:
                    // a later `locals:` replaces an earlier one completely.
                    keys.clear();
                    let target = match &*v.node {
                        ExprNode::Send { recv: Some(inner), method, args, block: None, .. }
                            if method.as_str() == "compact" && args.is_empty() =>
                        {
                            inner
                        }
                        _ => v,
                    };
                    if let ExprNode::Hash { entries: le, .. } = &*target.node {
                        for (lk, _) in le {
                            match &*lk.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => {
                                    keys.push(value.as_str().to_string());
                                }
                                ExprNode::Lit { value: Literal::Str { value } } => {
                                    keys.push(value.clone());
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        });
        keys
    }

    fn extract_render_target_from_expr(expr: &Expr) -> (Option<String>, bool) {
        let mut target: Option<String> = None;
        let mut has_partial = false;
        visit_kwarg_entries(expr, &mut |entries| {
            for (k, v) in entries {
                let key = match &*k.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                    _ => "",
                };
                match key {
                    "partial" => has_partial = true,
                    "template" | "action" => match &*v.node {
                        ExprNode::Lit { value: Literal::Str { value } } => {
                            target = Some(value.clone());
                        }
                        ExprNode::Lit { value: Literal::Sym { value } } => {
                            target = Some(value.as_str().to_string());
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        });
        (target, has_partial)
    }

    fn scan(
        e: &Expr,
        own_module: Option<&str>,
        inheritor_modules: &[String],
        existing_views: &crate::det::HashSet<(String, String)>,
        active_format: Option<&str>,
        format_var: Option<&str>,
        acc: &mut crate::det::HashMap<(String, String), BTreeSet<String>>,
    ) {
        // Mirror `lower::controller::body` `respond_to` format marking so
        // renders inside `format.json { ... }`, `format.turbo_stream { ... }`,
        // `format.any(:json, ...) { ... }`, etc. collect locals for the exact
        // format-qualified template that controller dispatch will render.
        if let ExprNode::Send { recv: None, method, args, block: Some(block_expr), .. } = &*e.node
            && method.as_str() == "respond_to"
            && args.is_empty()
        {
            if let ExprNode::Lambda { params, body, .. } = &*block_expr.node {
                let fv = params.first().map(|s| s.as_str());
                scan(body, own_module, inheritor_modules, existing_views, None, fv, acc);
                return;
            }
        }
        if let ExprNode::Send { recv: Some(recv), method, args, block: Some(block_expr), .. } =
            &*e.node
            && let ExprNode::Var { name, .. } = &*recv.node
            && format_var.is_some_and(|fv| fv == name.as_str())
        {
            let arm_body = match &*block_expr.node {
                ExprNode::Lambda { body, .. } => body,
                _ => block_expr,
            };
            if matches!(method.as_str(), "any" | "all") && !args.is_empty() {
                let mut literal_fmts: Vec<&str> = Vec::new();
                for a in args {
                    match &*a.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => {
                            literal_fmts.push(value.as_str());
                        }
                        ExprNode::Lit { value: Literal::Str { value } } => {
                            literal_fmts.push(value.as_str());
                        }
                        _ => {}
                    }
                }
                if literal_fmts.is_empty() {
                    scan(arm_body, own_module, inheritor_modules, existing_views, None, format_var, acc);
                } else {
                    for fmt_name in literal_fmts {
                        let next_fmt = match fmt_name {
                            "html" | "any" | "all" => None,
                            other => Some(other),
                        };
                        scan(arm_body, own_module, inheritor_modules, existing_views, next_fmt, format_var, acc);
                    }
                }
            } else {
                let next_fmt = match method.as_str() {
                    "html" | "any" | "all" => None,
                    other => Some(other),
                };
                scan(arm_body, own_module, inheritor_modules, existing_views, next_fmt, format_var, acc);
            }
            return;
        }
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
            if (method.as_str() == "render" || method.as_str() == "render_to_string")
                && !args.is_empty()
            {
                let mut trailing_formats: Option<Vec<String>> = None;
                for a in &args[1..] {
                    if let Some(f) = extract_formats_from_expr(a) {
                        trailing_formats = Some(f);
                    }
                }
                match &*args[0].node {
                    ExprNode::Lit { value: Literal::Sym { value } } => {
                        let target = value.as_str();
                        let mut keys = Vec::new();
                        for a in &args[1..] {
                            keys.extend(extract_locals_from_expr(a));
                        }
                        if !keys.is_empty() {
                            for key in resolve_targets_for_formats(
                                target,
                                trailing_formats.as_deref(),
                                active_format,
                                own_module,
                                inheritor_modules,
                                false,
                                existing_views,
                            ) {
                                acc.entry(key).or_default().extend(keys.iter().cloned());
                            }
                        }
                    }
                    ExprNode::Lit { value: Literal::Str { value } } => {
                        // `mark_render_format` does not tag String targets with
                        // negotiated formats — only explicit `format:` / `formats:` applies.
                        let mut keys = Vec::new();
                        for a in &args[1..] {
                            keys.extend(extract_locals_from_expr(a));
                        }
                        if !keys.is_empty() {
                            for key in resolve_targets_for_formats(
                                value,
                                trailing_formats.as_deref(),
                                None,
                                own_module,
                                inheritor_modules,
                                true,
                                existing_views,
                            ) {
                                acc.entry(key).or_default().extend(keys.iter().cloned());
                            }
                        }
                    }
                    _ => {
                        let (target, has_partial) = extract_render_target_from_expr(&args[0]);
                        if !has_partial {
                            let fmts_owned = trailing_formats
                                .or_else(|| extract_formats_from_expr(&args[0]));
                            let mut keys = extract_locals_from_expr(&args[0]);
                            for a in &args[1..] {
                                keys.extend(extract_locals_from_expr(a));
                            }
                            if !keys.is_empty()
                                && let Some(t) = target.as_deref()
                            {
                                for key in resolve_targets_for_formats(
                                    t,
                                    fmts_owned.as_deref(),
                                    active_format,
                                    own_module,
                                    inheritor_modules,
                                    false,
                                    existing_views,
                                ) {
                                    acc.entry(key).or_default().extend(keys.iter().cloned());
                                }
                            }
                        }
                    }
                }
            }
        }
        // Propagate `active_format` with the exact reach of `mark_render_format`
        // (`src/lower/controller/body.rs`): `Seq` and `If` branches for every
        // format, and all descendants for feed formats (`rss`/`atom`/`xml`).
        if let Some(fmt) = active_format {
            if matches!(fmt, "rss" | "atom" | "xml") {
                e.node.for_each_child(&mut |c| {
                    scan(c, own_module, inheritor_modules, existing_views, active_format, format_var, acc)
                });
            } else {
                match &*e.node {
                    ExprNode::Seq { exprs } => {
                        for c in exprs {
                            scan(c, own_module, inheritor_modules, existing_views, active_format, format_var, acc);
                        }
                    }
                    ExprNode::If { cond, then_branch, else_branch } => {
                        scan(cond, own_module, inheritor_modules, existing_views, None, format_var, acc);
                        scan(then_branch, own_module, inheritor_modules, existing_views, active_format, format_var, acc);
                        scan(else_branch, own_module, inheritor_modules, existing_views, active_format, format_var, acc);
                    }
                    _ => {
                        e.node.for_each_child(&mut |c| {
                            scan(c, own_module, inheritor_modules, existing_views, None, format_var, acc)
                        });
                    }
                }
            }
        } else {
            e.node.for_each_child(&mut |c| {
                scan(c, own_module, inheritor_modules, existing_views, None, format_var, acc)
            });
        }
    }

    let controller_mod = |c: &crate::dialect::Controller| -> Option<String> {
        c.name
            .0
            .as_str()
            .strip_suffix("Controller")
            .filter(|s| !s.is_empty() && *s != "Application")
            .map(str::to_string)
    };
    let is_ancestor = |parent_name: &ClassId, child: &crate::dialect::Controller| -> bool {
        let mut cur = child.parent.as_ref();
        let mut depth = 0usize;
        while let Some(pid) = cur {
            if depth >= 8 {
                break;
            }
            if pid == parent_name {
                return true;
            }
            let Some(p) = controllers.iter().find(|x| &x.name == pid) else { break };
            cur = p.parent.as_ref();
            depth += 1;
        }
        false
    };

    for c in controllers {
        let own_mod = controller_mod(c);
        let inheritors: Vec<String> = controllers
            .iter()
            .filter(|other| other.name != c.name && is_ancestor(&c.name, other))
            .filter_map(controller_mod)
            .collect();
        for a in c.actions() {
            scan(&a.body, own_mod.as_deref(), &inheritors, &existing_views, None, None, &mut acc);
        }
    }

    acc.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect()
}

pub(crate) fn action_view_ivar_map(
    views: &[crate::dialect::View],
    controllers: &[crate::dialect::Controller],
    models: &[crate::dialect::Model],
) -> crate::det::HashMap<(String, String), ViewArgs> {
    // The controller passes an action view its full render-tree ivar
    // closure (its own reads ∪ its partials' needs, including dynamic-
    // partial pools), matching the view's generated params — so an ivar a
    // deep partial reads (e.g. @user) is threaded even when the action
    // view itself doesn't read it.
    let closures = view_ivar_closures(views, controllers);
    let json_closures = crate::lower::jbuilder_to_library::jbuilder_ivar_closures(views, models);
    let stems = PartialStems::of(views);
    let request_context = request_context_views(views);
    let template_locals = action_template_locals_keys(views, controllers);
    let mut out = crate::det::HashMap::default();
    for v in views {
        let (dir, base) = split_view_name(v.name.as_str());
        if is_layout_dir(dir, false) || base.starts_with('_') {
            continue;
        }
        // `json` joins the ERB formats HERE and not in
        // `renders_through_view_path`: that predicate is the ingest/emit
        // MATCHED PAIR for templates rendered through the ERB path, and
        // a jbuilder template is emitted by a different lowerer
        // entirely. What it shares is this question — which controller
        // ivars does the render call site have to pass — and answering
        // it for json is what lets a jbuilder view read an ivar the
        // NAME CONVENTION would not have guessed. campfire's
        // autocomplete index renders `@page.records`, and `@page` is
        // assigned inside a runtime method, so there is no
        // controller-side assignment for the fallback to find either:
        // the call site passed nothing and the def took one argument.
        if !crate::lower::view::lowers_through_view_path(v) && !v.jbuilder {
            continue;
        }
        // Top-level templates (`views/not_found.erb`-style trees) key
        // under the empty module — `Views.<stem>` — so controller-side
        // `render "not_found"` resolves them through the same contract
        // lookup as controller-scoped views.
        let module = if dir.is_empty() {
            String::new()
        } else {
            camelize_path(&snake_case(dir))
        };
        // Key by the FORMAT-QUALIFIED stem, matching the lowered method
        // name. Keying a `.turbo_stream.erb` under the bare stem would
        // make the html render's contract lookup find it — and the html
        // branch would then emit a call to a `Views::X.<action>` that
        // doesn't exist, instead of the MissingTemplate raise Rails
        // gives for an html request to a turbo_stream-only action.
        // Key by the RAW stem, format-qualified for a non-html view.
        // NOT `view_method_name_for` — that also applies the reserved-word
        // `_` prefix (`new` → `_new`), and the render rewrite looks this
        // up by the raw action name, so prefixing here turns every
        // `new`/`edit`-shaped action into a contract miss and a spurious
        // MissingTemplate raise.
        let stem = if v.format.as_str() == "html" {
            base.to_string()
        } else {
            format!("{base}_{}", v.format.as_str())
        };
        let key = (module, stem);
        // A json view's closure is the jbuilder render tree's
        // (`jbuilder_ivar_closures`: its own reads and those of the
        // partials it renders, which it passes on); `view_ivar_closures`
        // walks the ERB tree, and a format-blind key would find an html
        // twin's there. The jbuilder lowerer derives its PARAMS from the
        // same map, so the two sides cannot disagree about arity.
        // The closure map is keyed the way `build_library_class` reads
        // it — `view_key_of`, the UNQUALIFIED stem — so a non-html view
        // must be looked up that way too. Reading it under the
        // format-qualified contract key missed, fell back to the ivars
        // in READ order, and the call passed them in a different order
        // than the lowered view declares (lobsters' `stories.rss.builder`
        // got `@title` where it takes `stories`).
        let ivars = if v.jbuilder {
            json_closures.get(&v.name).cloned()
        } else {
            view_key_of(v, &stems)
                .and_then(|k| closures.get(&k))
                .or_else(|| closures.get(&key))
                .cloned()
        }
        .unwrap_or_else(|| view_read_ivars(&v.body));
        let uses_action_name = view_uses_bare_name(&v.body, "action_name") || request_context.contains(v.name.as_str());
        let uses_controller_name = view_uses_bare_name(&v.body, "controller_name") || request_context.contains(v.name.as_str());
        let uses_path_parameters = view_uses_url_options_hash(&v.body) || request_context.contains(v.name.as_str());
        let strict_names: crate::det::HashSet<&str> = v
            .strict_locals
            .iter()
            .flatten()
            .map(|p| p.name.as_str())
            .collect();
        let ivar_safe: crate::det::HashSet<String> =
            ivars.iter().map(|s| crate::naming::safe_local(s.as_str())).collect();
        let locals: Vec<(Symbol, bool)> = if v.jbuilder {
            Vec::new()
        } else {
            let template_la_presence = local_assigns_presence_keys(&v.body);
            template_locals
                .get(&key)
                .into_iter()
                .flatten()
                .map(|k| {
                    let collides_implicit = match k.as_str() {
                        "notice" | "alert" => true,
                        "action_name" => uses_action_name && !ivar_safe.contains("action_name"),
                        "controller_name" => {
                            uses_controller_name && !ivar_safe.contains("controller_name")
                        }
                        "path_parameters" => {
                            uses_path_parameters && !ivar_safe.contains("path_parameters")
                        }
                        _ => false,
                    };
                    let needs_presence =
                        (collides_implicit && !strict_names.contains(k.as_str()))
                            || strict_local_default(v, k).is_some()
                            || template_la_presence.iter().any(|p| p == k);
                    (Symbol::from(k.as_str()), needs_presence)
                })
                .collect()
        };
        out.insert(
            key,
            ViewArgs {
                ivars,
                uses_action_name,
                uses_controller_name,
                uses_path_parameters,
                is_jbuilder: v.jbuilder,
                locals,
            },
        );
    }
    out
}

/// True when the view body references `name` as a bare identifier — a
/// no-recv/no-arg Send (`action_name`) or a Var (`action_name` already
/// lowered to a local). Used to surface controller-context helpers
/// (action_name/controller_name) as view params only when actually used.
/// True when the view body holds a `url_for` options hash in a URL
/// argument (`link_to "Next", {controller: controller_name, action:
/// action_name, page: @page + 1}`), the shape `lower_url_option_helpers`
/// resolves. Same collector, so the two cannot disagree.
pub(crate) fn view_uses_url_options_hash(body: &Expr) -> bool {
    let mut sets = Vec::new();
    crate::lower::routes_to_library::collect_url_option_key_sets(body, &mut sets);
    !sets.is_empty()
}

/// A URL a view builds from a Hash known only at run time (`link_to
/// "Page 2", @moderation_params.merge(page: 2)`): not a literal Hash,
/// which `emit_url_options_hash` resolves, but a value the analyzer
/// typed as a Hash.
pub(crate) fn dynamic_url_hash(url: &Expr) -> bool {
    // Not only a Hash: `url_for` reads request parameters (`params.merge(page: 2)`) the same way.
    !matches!(&*url.node, ExprNode::Hash { .. })
        && match url.ty.as_ref().map(crate::ty::Ty::peel_nilable) {
            Some(crate::ty::Ty::Hash { .. }) => true,
            Some(crate::ty::Ty::Class { id, .. }) => id.0.as_str() == "ActionController::Parameters",
            _ => false,
        }
}

/// Does the view link to a [`dynamic_url_hash`] URL? Such a view reads
/// the request's controller, action and path parameters.
pub(crate) fn view_uses_dynamic_url_hash(body: &Expr) -> bool {
    fn walk(e: &Expr) -> bool {
        if let ExprNode::Send { recv: None, method, args, block, .. } = &*e.node {
            let url = if block.is_some() && matches!(method.as_str(), "link_to" | "button_to") {
                args.first()
            } else {
                match crate::lower::view::classify_view_helper(method.as_str(), args) {
                    Some(crate::lower::view::ViewHelperKind::LinkTo { url, .. })
                    | Some(crate::lower::view::ViewHelperKind::LinkToIf { url, .. })
                    | Some(crate::lower::view::ViewHelperKind::ButtonTo { target: url, .. }) => Some(url),
                    _ => None,
                }
            };
            // A conditional URL resolves branch by branch (`emit_url_arg`).
            fn any_branch(url: &Expr) -> bool {
                match &*url.node {
                    ExprNode::If { then_branch, else_branch, .. } => any_branch(then_branch) || any_branch(else_branch),
                    _ => dynamic_url_hash(url),
                }
            }
            if url.is_some_and(any_branch) {
                return true;
            }
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || walk(c));
        found
    }
    walk(body)
}

/// The views that need the request's controller, action and path
/// parameters for a [`dynamic_url_hash`] URL or a recalled route segment
/// (`route_param_recall`), or a partial reading `action_name` /
/// `controller_name` itself (auction-rails' form marks itself submitted
/// `if action_name == "create"`): those reading one, and those rendering
/// a partial that does, so the values reach the partial.
pub(crate) fn request_context_views(views: &[View]) -> crate::det::HashSet<String> {
    let mut out: crate::det::HashSet<String> =
        views.iter().filter(|v| reads_request_context(v)).map(|v| v.name.as_str().to_string()).collect();
    if out.is_empty() {
        return out;
    }
    let pools = crate::det::HashMap::default();
    let stems = PartialStems::of(views);
    let mut callers: crate::det::HashMap<ViewKey, Vec<&View>> = crate::det::HashMap::default();
    for view in views {
        for key in render_partial_keys(&view.body, split_view_name(view.name.as_str()).0, &pools, &stems) {
            callers.entry(key).or_default().push(view);
        }
    }
    let mut left: Vec<&View> = views.iter().filter(|v| out.contains(v.name.as_str())).collect();
    while let Some(view) = left.pop() {
        if !split_view_name(view.name.as_str()).1.starts_with('_') {
            continue;
        }
        for caller in view_key_of(view, &stems).iter().filter_map(|key| callers.get(key)).flatten() {
            if out.insert(caller.name.as_str().to_string()) {
                // Every format's template of the name, whose partials' keys may differ.
                left.extend(views.iter().filter(|v| v.name == caller.name));
            }
        }
    }
    out
}

fn reads_request_context(v: &View) -> bool {
    view_uses_dynamic_url_hash(&v.body)
        || view_uses_bare_name(&v.body, "path_parameters")
        || (split_view_name(v.name.as_str()).1.starts_with('_')
            && (view_uses_bare_name(&v.body, "action_name") || view_uses_bare_name(&v.body, "controller_name")))
}

pub(crate) fn view_uses_bare_name(body: &Expr, name: &str) -> bool {
    fn walk(e: &Expr, name: &str) -> bool {
        let hit = match &*e.node {
            ExprNode::Var { name: n, .. } => n.as_str() == name,
            ExprNode::Send { recv: None, method, args, block, .. } => {
                method.as_str() == name && args.is_empty() && block.is_none()
            }
            _ => false,
        };
        if hit {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| {
            if !found {
                found = walk(c, name);
            }
        });
        found
    }
    walk(body, name)
}

/// A view's identity key for the render graph / closure map:
/// `(module, stem)` matching `views_module_name(controller)` ==
/// `camelize(snake_case(dir))` plus the rendered action/partial name.
pub(crate) type ViewKey = (String, String);

/// The stem each partial goes by: its base name without the underscore,
/// except for a partial whose method a template in the same directory
/// already defines — `posts/_show` beside `posts/show`, or `_new` beside
/// `new` (both `_new`, see `view_method_name`).
///
/// Rails tells those two apart by the underscore: `render "show"` finds
/// the partial, the action's render finds the template. A stem has no
/// underscore, so the pair would share one `ViewKey` and one
/// `Views::Posts.show` — a method defined twice, which spinel refuses and
/// CRuby settles by keeping whichever file loads last. The partial of
/// such a pair goes by `show_partial` instead (one more `_partial` while
/// any template in the directory, or a partial renamed before it,
/// already defines a method that name would), for its method and its
/// key alike; every other partial keeps its stem, so an app without a
/// pair lowers exactly as before.
///
/// Every site resolving a partial name to its key or method goes through
/// here, so the def and its callers cannot disagree.
#[derive(Clone, Debug, Default)]
pub(crate) struct PartialStems(crate::det::HashMap<ViewKey, String>);

impl PartialStems {
    pub(crate) fn of(views: &[View]) -> Self {
        use crate::det::{HashMap, HashSet};
        use std::collections::BTreeMap;
        // Every method a template defines in its module under `stem`:
        // ERB's format-qualified name, plus the `_into` variant the buffer
        // pass adds beside it when it can (`buffer_variant`), or
        // jbuilder's `<stem>_json`.
        let methods = |v: &View, stem: &str| -> Vec<Symbol> {
            if v.jbuilder {
                match v.analysis_only {
                    true => Vec::new(),
                    false => vec![Symbol::from(format!("{stem}_json"))],
                }
            } else if crate::lower::view::lowers_through_view_path(v) {
                let m = crate::lower::view::view_method_name_for(stem, v.format.as_str());
                let into = crate::lower::view_buffer_passing::INTO_SUFFIX;
                let variant = buffer_variant(v).then(|| Symbol::from(format!("{m}{into}")));
                std::iter::once(m).chain(variant).collect()
            } else {
                Vec::new()
            }
        };
        // Keyed by the MODULE a directory emits into, not the directory:
        // `product-item/` and `product_item/` are both `Views::ProductItem`.
        let mut templates: HashSet<(String, Symbol)> = HashSet::default();
        // Every name each module already answers to, partial or not.
        let mut taken: HashMap<String, HashSet<Symbol>> = HashMap::default();
        // Each partial's formats, in name order so allocation is stable.
        let mut partials: BTreeMap<(String, &str), Vec<&View>> = BTreeMap::new();
        for v in views {
            let (dir, base) = split_view_name(v.name.as_str());
            let module = camelize_path(&snake_case(dir));
            let stem = base.trim_start_matches('_');
            let own = methods(v, stem);
            let names = taken.entry(module.clone()).or_default();
            names.insert(Symbol::from(stem));
            names.extend(own.iter().cloned());
            match base.starts_with('_') {
                true => partials.entry((module, stem)).or_default().push(v),
                false => templates.extend(own.into_iter().map(|m| (module.clone(), m))),
            }
        }
        let mut renamed = HashMap::default();
        for ((module, stem), formats) in partials {
            let collides = formats
                .iter()
                .flat_map(|v| methods(v, stem))
                .any(|m| templates.contains(&(module.clone(), m)));
            if !collides {
                continue;
            }
            // Clear of every name in the module, including the ones
            // given out before this one.
            let names = taken.entry(module.clone()).or_default();
            let mut candidate = format!("{stem}_partial");
            while names.contains(&Symbol::from(candidate.as_str()))
                || formats.iter().flat_map(|v| methods(v, &candidate)).any(|m| names.contains(&m))
            {
                candidate.push_str("_partial");
            }
            names.insert(Symbol::from(candidate.as_str()));
            names.extend(formats.iter().flat_map(|v| methods(v, &candidate)));
            renamed.insert((module, stem.to_string()), candidate);
        }
        Self(renamed)
    }

    /// The stem of the partial `base` (`"show"` or `"_show"`) in `module`.
    pub(crate) fn stem(&self, module: &str, base: &str) -> String {
        let stem = base.trim_start_matches('_');
        self.0
            .get(&(module.to_string(), stem.to_string()))
            .cloned()
            .unwrap_or_else(|| stem.to_string())
    }

    pub(crate) fn key(&self, module: &str, base: &str) -> ViewKey {
        (module.to_string(), self.stem(module, base))
    }

    /// The method a caller outside the view lowering names the partial
    /// `base` in `dir` by (`users`, `"mention"` → `mention`).
    pub(crate) fn method(&self, dir: &str, base: &str) -> Symbol {
        crate::lower::view::view_method_name(&self.stem(&camelize_path(&snake_case(dir)), base))
    }
}

/// Whether the buffer pass gives an ERB template an `_into` variant. It
/// forwards no keyword or rest parameter (`view_buffer_passing`), and a
/// strict-locals partial takes every local after its record as a
/// keyword (`build_library_class`), so only one declaring a single local
/// keeps the variant.
fn buffer_variant(v: &View) -> bool {
    let is_partial = split_view_name(v.name.as_str()).1.starts_with('_');
    if is_partial && v.strict_kwrest.is_some() {
        return false;
    }
    v.strict_locals.as_ref().filter(|_| is_partial).is_none_or(|locals| locals.len() <= 1)
}

/// Per-PARTIAL extras list ((module, method) → collect_extra_params
/// output), so a render call site carrying an explicit `locals:` hash
/// can bind values to the partial's trailing extra params positionally.
/// Mirrors the def-site computation in build_library_class exactly —
/// same ivar rewrite, same trim, same collector — so the orders can't
/// drift.
pub(super) fn partial_extras_map(
    app: &App,
) -> crate::det::HashMap<(String, String), Vec<String>> {
    let known_models: Vec<String> =
        app.models.iter().map(|m| m.name.0.as_str().to_string()).collect();
    let closures = view_ivar_closures(&app.views, &app.controllers);
    let keys_map = render_locals_keys(&app.views, &app.controllers, &app.library_classes, &app.models);
    let stems = PartialStems::of(&app.views);
    let collection_locals = collection_element_locals(&app.views, app);
    let ivar_records = ivar_record_partials(&app.views, &app.controllers, &app.library_classes);
    let request_context = request_context_views(&app.views);
    let form_bindings = partial_form_bindings(&app.views, &app.library_classes);
    let mut out: crate::det::HashMap<(String, String), Vec<String>> =
        crate::det::HashMap::default();
    for view in &app.views {
        let (dir, base) = split_view_name(view.name.as_str());
        if dir.is_empty() || !base.starts_with('_') {
            continue;
        }
        let key = stems.key(&camelize_path(&snake_case(dir)), base);
        let arg_name = effective_record_arg(view, &collection_locals, &known_models, &stems);
        let closure_raw: Vec<Symbol> = closures.get(&key).cloned().unwrap_or_default();
        let keys = keys_map.get(&key).map(Vec::as_slice);
        let ivar_locals =
            view_ivar_locals(view, &closure_raw, &locals_apart_from_ivars(view, &key, &arg_name, &ivar_records, keys));
        let (_rewritten, mut extras) = rewritten_extras(view, &ivar_locals, &arg_name, keys, request_context.contains(view.name.as_str()));
        // locals-key params — mirrors the def site's append exactly.
        let closure: Vec<String> =
            closure_raw.iter().map(|s| ivar_local(&ivar_locals, s.as_str())).collect();
        if let Some(keys) = keys_map.get(&key) {
            for k in keys {
                if crate::naming::safe_local(k) != arg_name && !extras.contains(k) {
                    extras.push(k.clone());
                }
            }
        }
        drop_closure_names(&mut extras, &closure);
        if let Some(binding) = form_bindings.get(&key).filter(|b| b.builder.is_none()) {
            extras.retain(|k| k != &binding.form_local);
        }
        if view.strict_locals.is_none() {
            append_local_assigns_presence_extras(&mut extras, &view.body);
        }
        out.insert(key, extras);
    }
    out
}

/// The partials whose body calls `<form>.file_field` on any receiver
/// (the builder arrives as a local of whatever name the caller chose).
fn multipart_partials(views: &[View]) -> crate::det::HashSet<ViewKey> {
    fn has_file_field(e: &Expr) -> bool {
        if matches!(&*e.node, ExprNode::Send { recv: Some(_), method, .. } if method.as_str() == "file_field") {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |child| {
            if !found && has_file_field(child) {
                found = true;
            }
        });
        found
    }
    let stems = PartialStems::of(views);
    views
        .iter()
        .filter(|v| {
            let (_dir, base) = split_view_name(v.name.as_str());
            base.starts_with('_') && has_file_field(&v.body)
        })
        .filter_map(|v| view_key_of(v, &stems))
        .collect()
}

/// Which of a key's views a render looks up. `view_key_of` drops the
/// partial's `_`, so `_show.html.erb` and `show.turbo_stream.erb` share
/// `("Articles", "show")`; Rails resolves `render "show"` among partials
/// only and `render template:` among templates only.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum ViewKind {
    Partial,
    Template,
}

/// Each lowered view's key with its kind and format. The key is
/// format-blind — `_note.html.erb` and `_note.turbo_stream.erb` share one
/// ivar closure, which both definitions take and every caller passes — so
/// the variant a render calls is told apart here (`ViewCtx::render_format`).
fn view_formats(views: &[View]) -> crate::det::HashSet<(ViewKey, ViewKind, String)> {
    let stems = PartialStems::of(views);
    views
        .iter()
        .filter(|v| crate::lower::view::lowers_through_view_path(v))
        .filter_map(|v| {
            let (_dir, base) = split_view_name(v.name.as_str());
            let kind = if base.starts_with('_') { ViewKind::Partial } else { ViewKind::Template };
            Some((view_key_of(v, &stems)?, kind, v.format.as_str().to_string()))
        })
        .collect()
}

fn view_key_of(v: &View, stems: &PartialStems) -> Option<ViewKey> {
    let (dir, base) = split_view_name(v.name.as_str());
    if dir.is_empty() {
        return None;
    }
    let module = camelize_path(&snake_case(dir));
    Some(match base.starts_with('_') {
        true => stems.key(&module, base),
        false => (module, base.to_string()),
    })
}

/// Whether a template in `dir` is a layout: anything in `layouts/`, and a
/// template (not a partial) further down, which `layout "admin/narrow"`
/// or a namespaced controller's `layouts/admin/reports` names.
/// Whether an html layout reads `action_name` (passed it by `layout_wrap_expr_with`), so the dispatcher must set it.
pub(crate) fn layout_reads_action_name(views: &[View]) -> bool {
    let request_context = request_context_views(views);
    views.iter().any(|v| {
        let (dir, base) = split_view_name(v.name.as_str());
        v.format.as_str() == "html"
            && is_layout_dir(dir, base.starts_with('_'))
            && !base.starts_with('_')
            && (view_uses_bare_name(&v.body, "action_name") || request_context.contains(v.name.as_str()))
    })
}

pub(crate) fn is_layout_dir(dir: &str, is_partial: bool) -> bool {
    dir == "layouts" || (!is_partial && dir.starts_with("layouts/"))
}

/// Ruby-emit-path layout wrap factory: the Expr for
///
/// ```ruby
/// Views::Layouts.application(<inner>, @<ivar>…, @flash?, @flash[:notice], @flash[:alert])
/// ```
///
/// mirroring the layout signature `build_library_class` constructs
/// (body, closure ivars, flash-if-used, then the uniform notice/alert
/// extras), for the layout template `layout` (`layouts/application`).
/// None when the app has no such html view.
/// Consumed by `emit::ruby::library::apply_layout_lowering`, which
/// rewrites each action's `render(Views::X.y(...))` — the controller
/// seam where the @ivars a layout reads are statically in scope. (The
/// generic dispatch previously wrapped layouts body-only; a layout
/// reading @user had no way to receive it there.)
pub fn layout_wrap_expr(app: &crate::App, layout: &str, inner: Expr) -> Option<Expr> {
    layout_wrap_expr_with(app, &LayoutReads::of(app), layout, inner)
}

/// What the templates of an app read, which every render a layout wraps is asked about.
pub(crate) struct LayoutReads {
    closures: crate::det::HashMap<ViewKey, Vec<Symbol>>,
    request_context: crate::det::HashSet<String>,
}

impl LayoutReads {
    pub(crate) fn of(app: &crate::App) -> Self {
        Self { closures: view_ivar_closures(&app.views, &app.controllers), request_context: request_context_views(&app.views) }
    }
}

/// `layout_wrap_expr` over reads the caller computed once for every render it wraps.
pub(crate) fn layout_wrap_expr_with(
    app: &crate::App,
    reads: &LayoutReads,
    layout: &str,
    inner: Expr,
) -> Option<Expr> {
    let stems = PartialStems::of(&app.views);
    let layout = app.views.iter().find(|v| v.format.as_str() == "html" && v.name.as_str() == layout)?;
    let key = view_key_of(layout, &stems)?;
    let ivars = reads.closures.get(&key).cloned().unwrap_or_default();
    let span = inner.span;
    let ivar = |name: &Symbol| Expr::new(span, ExprNode::Ivar { name: name.clone() });
    let flash_slot = |slot: &str| {
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    span,
                    ExprNode::Ivar { name: Symbol::from("flash") },
                )),
                method: Symbol::from("[]"),
                args: vec![Expr::new(
                    span,
                    ExprNode::Lit { value: Literal::Sym { value: Symbol::from(slot) } },
                )],
                block: None,
                parenthesized: true,
            },
        )
    };
    let mut args: Vec<Expr> = vec![inner];
    for iv in &ivars {
        args.push(ivar(iv));
    }
    if view_uses_bare_name(&layout.body, "flash") {
        args.push(ivar(&Symbol::from("flash")));
    }
    args.push(flash_slot("notice"));
    args.push(flash_slot("alert"));
    // The extras `collect_extra_params` gives the layout's def, in its order. Not the action's literal names, as an
    // action's own view gets them: a layout also wraps a render from a filter or an inherited action.
    let request_context = reads.request_context.contains(layout.name.as_str());
    let controller_send = |name: &str| {
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::SelfRef)),
                method: Symbol::from(name),
                args: vec![],
                block: None,
                parenthesized: true,
            },
        )
    };
    if request_context || view_uses_bare_name(&layout.body, "action_name") {
        args.push(controller_send("action_name"));
    }
    if request_context || view_uses_bare_name(&layout.body, "controller_name") {
        args.push(controller_send("controller_name"));
    }
    if request_context || view_uses_url_options_hash(&layout.body) {
        args.push(ivar(&Symbol::from("path_parameters")));
    }
    let path = std::iter::once("Views").chain(key.0.split("::")).map(Symbol::from).collect();
    Some(Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::Const { path })),
            method: crate::lower::view::view_method_name(&key.1),
            args,
            block: None,
            parenthesized: true,
        },
    ))
}

/// Transitive instance-variable closure per view: the ivars a view NEEDS
/// = the ivars its own template reads ∪ the ivars every partial it renders
/// needs (recursively). This is the typed alternative to a dynamic
/// assigns-bag — each needed ivar threads through as a typed positional
/// param (view params + partial call-site args both read this map, so they
/// agree). Dynamic partial names (`render partial: @x`) can't be resolved
/// statically, so that subtree's needs aren't folded in (those renders are
/// nil-guarded by the caller). Keyed for every html view (action +
/// partial).
pub(crate) fn view_ivar_closures(
    views: &[View],
    controllers: &[crate::dialect::Controller],
) -> crate::det::HashMap<ViewKey, Vec<Symbol>> {
    use std::collections::BTreeSet;
    use crate::det::HashMap;
    let pools = dynamic_partial_pools(controllers);
    let stems = PartialStems::of(views);
    let mut closure: HashMap<ViewKey, BTreeSet<Symbol>> = HashMap::default();
    let mut edges: HashMap<ViewKey, Vec<ViewKey>> = HashMap::default();
    for v in views {
        if !crate::lower::view::lowers_through_view_path(v) {
            continue;
        }
        let Some(key) = view_key_of(v, &stems) else { continue };
        let (dir, _) = split_view_name(v.name.as_str());
        let reads: BTreeSet<Symbol> = view_read_ivars(&v.body).into_iter().collect();
        closure.entry(key.clone()).or_default().extend(reads);
        let mut child_keys = render_partial_keys(&v.body, dir, &pools, &stems);
        // A `render partial: @above` folds every pooled candidate partial's
        // ivar needs into this view, so the dispatch's arms have their
        // closure args threaded as params here. The pool entries' ivar-
        // valued locals (`locals: {tag: @tag}`) count as reads of THIS
        // view — the arm rebinds them onto the partial's declared locals.
        let (dyn_keys, dyn_locals_ivars) = dynamic_render_edges(&v.body, dir, &pools, &stems);
        child_keys.extend(dyn_keys);
        closure.entry(key.clone()).or_default().extend(dyn_locals_ivars);
        edges.entry(key).or_default().extend(child_keys);
    }
    // Fixpoint: propagate each partial's needs up to every view that
    // renders it, until no set grows.
    loop {
        let mut changed = false;
        let keys: Vec<ViewKey> = edges.keys().cloned().collect();
        for key in keys {
            let children = edges.get(&key).cloned().unwrap_or_default();
            let mut add: BTreeSet<Symbol> = BTreeSet::new();
            for child in &children {
                if let Some(c) = closure.get(child) {
                    add.extend(c.iter().cloned());
                }
            }
            let entry = closure.entry(key).or_default();
            for s in add {
                if entry.insert(s) {
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    closure
        .into_iter()
        .map(|(k, set)| (k, set.into_iter().collect()))
        .collect()
}

/// For each partial rendered as an explicitly-named COLLECTION, the local
/// its call sites bind the element to.
///
/// Rails' rule is `as:` when given, else the PARTIAL's base name — not
/// the directory singular the arg convention otherwise infers. Only the
/// `CollectionNamed` shape needs recording: the bare `render articles`
/// and association forms bind the collection's singular, which is what
/// the convention already produces.
///
/// A partial two call sites bind DIFFERENTLY has no single right answer,
/// so it is dropped and keeps the convention arg.
fn collection_element_locals(
    views: &[View],
    app: &App,
) -> crate::det::HashMap<ViewKey, String> {
    let stems = PartialStems::of(views);
    let (mut out, conflicted) = collection_element_locals_from_views(views, &stems);
    // The partials the FRAMEWORK renders, whose call site is Action
    // Text's `render_action_text_attachment` — `render(partial:
    // attachment.to_attachable_partial_path, object: attachment, as:
    // attachment.model_name.element)`. Same rule as a collection
    // render, same reason it is not guessed from the body: the local
    // is the class's element (`user`, `opengraph_embed`), which for
    // campfire's `action_text/attachables/_opengraph_embed` is neither
    // the directory's singular (`attachable`) nor anything the body
    // could be trusted to reveal. An app call site that says otherwise
    // wins, as it does for a collection.
    for binding in crate::lower::attachable::attachable_partial_bindings(app) {
        let key = partial_name_to_key(&binding.partial, "", &stems);
        if conflicted.contains(&key) {
            continue;
        }
        out.entry(key).or_insert(binding.local);
    }
    out
}

/// Collection `as:` / element locals from view bodies only (no attachable
/// framework bindings). Shared by `partial_call_contracts`, which has no
/// `App`, and `collection_element_locals`.
fn collection_element_locals_from_views(
    views: &[View],
    stems: &PartialStems,
) -> (
    crate::det::HashMap<ViewKey, String>,
    crate::det::HashSet<ViewKey>,
) {
    use crate::det::{HashMap, HashSet};
    let mut out: HashMap<ViewKey, String> = HashMap::default();
    let mut conflicted: HashSet<ViewKey> = HashSet::default();
    let mut objects = ElementLocals::default();
    for view in views {
        let (dir, _) = split_view_name(view.name.as_str());
        let mut collections = ElementLocals { out: std::mem::take(&mut out), conflicted: std::mem::take(&mut conflicted) };
        collect_collection_element_locals(&view.body, dir, stems, &mut collections, &mut objects);
        (out, conflicted) = (collections.out, collections.conflicted);
    }
    // An object render's local names the partial only where no
    // collection render does, so a partial a collection binds keeps
    // that binding (an object render's call passes its object as the
    // record either way).
    for (key, local) in objects.out {
        if !out.contains_key(&key) && !conflicted.contains(&key) {
            out.insert(key, local);
        }
    }
    for key in objects.conflicted {
        if !out.contains_key(&key) {
            conflicted.insert(key);
        }
    }
    (out, conflicted)
}

/// Call sites' element locals by partial, and the partials whose call
/// sites disagree.
#[derive(Default)]
struct ElementLocals {
    out: crate::det::HashMap<ViewKey, String>,
    conflicted: crate::det::HashSet<ViewKey>,
}

/// The record arg a view / partial takes: an unambiguous collection
/// element local (`as:`) when every call site agrees, else the directory
/// convention. Def site, `partial_call_contracts`, and `partial_extras_map`
/// all use this so `flash_locals` hands the same name.
fn effective_record_arg(
    view: &View,
    collection_locals: &crate::det::HashMap<ViewKey, String>,
    known_models: &[String],
    stems: &PartialStems,
) -> String {
    let (dir, base) = split_view_name(view.name.as_str());
    let stem = base.trim_start_matches('_');
    view_key_of(view, stems)
        .and_then(|k| collection_locals.get(&k).cloned())
        .map(|local| crate::naming::safe_local(&local))
        .unwrap_or_else(|| infer_view_arg(stem, dir, base.starts_with('_'), known_models))
}

fn collect_collection_element_locals(
    e: &Expr,
    dir: &str,
    stems: &PartialStems,
    collections: &mut ElementLocals,
    objects: &mut ElementLocals,
) {
    if let ExprNode::Send { recv, method, args, block, .. } = &*e.node {
        if let Some(crate::lower::view::RenderPartial::CollectionNamed {
            partial,
            as_name,
            ..
        }) = crate::lower::view::classify_render_partial(
            recv.as_ref(),
            method.as_str(),
            args,
            block.as_ref(),
            &|_| true,
            &|_| false,
        ) {
            let key = partial_name_to_key(partial, dir, stems);
            let local = as_name
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    let base = partial.rsplit('/').next().unwrap_or(partial);
                    base.trim_start_matches('_').to_string()
                });
            record_element_local(key, local, collections);
        } else if method.as_str() == "render"
            && recv.is_none()
            && let Some((partial, local)) = object_render_local(args)
        {
            record_element_local(partial_name_to_key(partial, dir, stems), local, objects);
        }
    }
    e.node.for_each_child(&mut |c| {
        collect_collection_element_locals(c, dir, stems, collections, objects)
    });
}

/// `render partial: "x/y", object: record[, as: "name"]`: the partial and
/// the local Rails hands it the object as, `as.to_sym` or the partial's
/// own name (`PartialRenderer`'s `as || template.variable`), as a
/// collection's element is.
fn object_render_local(args: &[Expr]) -> Option<(&str, String)> {
    let [arg] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    let value = |key: &str| {
        entries.iter().find_map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key => Some(v),
            _ => None,
        })
    };
    if value("collection").is_some() {
        return None;
    }
    value("object")?;
    let ExprNode::Lit { value: Literal::Str { value: partial } } = &*value("partial")?.node else {
        return None;
    };
    let local = match value("as").map(|v| &*v.node) {
        None => partial.rsplit('/').next().unwrap_or(partial).trim_start_matches('_').to_string(),
        Some(ExprNode::Lit { value: Literal::Sym { value } }) => value.as_str().to_string(),
        Some(ExprNode::Lit { value: Literal::Str { value } }) => value.as_str().to_string(),
        Some(_) => return None,
    };
    Some((partial.as_str(), local))
}

/// One call site's element local for a partial. Two sites that disagree
/// leave the partial on its convention name.
fn record_element_local(key: ViewKey, local: String, seen: &mut ElementLocals) {
    if seen.conflicted.contains(&key) {
        return;
    }
    match seen.out.get(&key) {
        Some(existing) if *existing != local => {
            seen.out.remove(&key);
            seen.conflicted.insert(key);
        }
        Some(_) => {}
        None => {
            seen.out.insert(key, local);
        }
    }
}

/// The partial views a body renders, as `ViewKey`s — for the render graph.
/// Resolves the same render shapes `classify_render_partial` recognizes;
/// unresolvable (dynamic) partial names are skipped.
fn render_partial_keys(
    body: &Expr,
    dir: &str,
    pools: &crate::det::HashMap<(String, Symbol), Vec<DynPoolEntry>>,
    stems: &PartialStems,
) -> Vec<ViewKey> {
    let mut out = Vec::new();
    collect_render_keys(body, dir, pools, stems, &mut out);
    out
}

fn collect_render_keys(
    e: &Expr,
    dir: &str,
    pools: &crate::det::HashMap<(String, Symbol), Vec<DynPoolEntry>>,
    stems: &PartialStems,
    out: &mut Vec<ViewKey>,
) {
    if let ExprNode::Send { recv, method, args, block, .. } = &*e.node {
        if let Some(rp) = crate::lower::view::classify_render_partial(
            recv.as_ref(),
            method.as_str(),
            args,
            block.as_ref(),
            &|_| true,
            &|n| pools.contains_key(&(dir.to_string(), Symbol::from(n))),
        ) {
            // Options-ivar renders (`render @above`) fold in via
            // `dynamic_render_edges`, not the static key path.
            if let Some(k) = render_partial_key(&rp, dir, stems) {
                out.push(k);
            }
        }
    }
    if let Some(k) = turbo_stream_partial_key(e, dir, stems) {
        out.push(k);
    }
    e.node.for_each_child(&mut |c| collect_render_keys(c, dir, pools, stems, out));
}

/// The partial a `turbo_stream.<action> target, partial: "x"` call
/// renders, which the walker lowers through the same partial call a
/// `render` gets, so it is an edge like any other.
///
/// Not the positional form (`turbo_stream.append target, @message`): the
/// walker renders `@message`'s partial only when it is a record, which
/// it tells from a String by analyzed types this graph does not have.
/// An edge for a String would thread an unrelated partial's ivars into
/// the caller.
fn turbo_stream_partial_key(e: &Expr, dir: &str, stems: &PartialStems) -> Option<ViewKey> {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*e.node else { return None };
    let ts = self::helpers::turbo_stream_partial(recv.as_ref(), method.as_str(), args)?;
    Some(partial_name_to_key(ts.partial, dir, stems))
}

/// Resolve a template-name string to its `(module, method)` ViewKey.
/// A slash form (`"stories/show"`) names an explicit module; a bare
/// name (`"show"`) resolves relative to `dir` (the rendering view's
/// directory). An action template's key is its name; a partial's is
/// [`partial_name_to_key`]'s.
pub(super) fn template_name_to_key(name: &str, dir: &str) -> ViewKey {
    let (d, n) = name.rsplit_once('/').unwrap_or((dir, name));
    (camelize_path(&snake_case(d)), n.trim_start_matches('_').to_string())
}

/// Resolve a partial-name string to its `(module, method)` ViewKey, the
/// way Rails' relative-partial-path lookup does (see
/// [`template_name_to_key`]), under the stem `stems` gives the partial.
pub(super) fn partial_name_to_key(name: &str, dir: &str, stems: &PartialStems) -> ViewKey {
    let (d, n) = name.rsplit_once('/').unwrap_or((dir, name));
    stems.key(&camelize_path(&snake_case(d)), n)
}

/// [`partial_name_to_key`] for a render outside any view directory
/// (`own_dir` None: a controller or library body), where only a slash
/// form names a partial.
fn partial_name_to_key_from(
    name: &str,
    own_dir: Option<&str>,
    stems: &PartialStems,
) -> Option<ViewKey> {
    (name.contains('/') || own_dir.is_some())
        .then(|| partial_name_to_key(name, own_dir.unwrap_or(""), stems))
}

fn render_partial_key(
    rp: &crate::lower::view::RenderPartial<'_>,
    dir: &str,
    stems: &PartialStems,
) -> Option<ViewKey> {
    use crate::lower::view::RenderPartial;
    Some(match rp {
        RenderPartial::Collection { name, .. } => {
            stems.key(&camelize_path(&snake_case(name)), &singularize(name))
        }
        // `render @message` — Rails' `to_partial_path`: the record's
        // own name, in its PLURAL directory (`messages/_message`). The
        // key has to be spelled the same way `emit_render_partial`
        // spells the call, or the partial's ivar closure is threaded
        // into a module nothing renders.
        RenderPartial::Record { name, .. } => {
            stems.key(&camelize_path(&crate::naming::pluralize_snake(name)), name)
        }
        RenderPartial::Association { method, .. } => {
            stems.key(&camelize_path(&snake_case(method)), &singularize(method))
        }
        RenderPartial::Named { partial, .. }
        | RenderPartial::NamedSplat { partial, .. }
        | RenderPartial::CollectionNamed { partial, .. } => {
            partial_name_to_key(partial, dir, stems)
        }
        RenderPartial::TypedCollection { partial, .. } | RenderPartial::TypedRecord { partial, .. } => partial_name_to_key(partial, dir, stems),
        // A full-template render is a render-graph edge like any other:
        // the caller's closure must cover the action view's.
        RenderPartial::Template { name } => template_name_to_key(name, dir),
        // `render layout: "rooms/layouts/new" do … end` — an edge like any
        // other named partial: the caller's closure must cover the
        // layout's, since the layout body reads the caller's ivars.
        RenderPartial::LayoutBlock { layout, .. } => partial_name_to_key(layout, dir, stems),
        // A dynamic name resolves to a POOL of keys, not one — folded into
        // the render graph separately (see `dynamic_render_edges`).
        RenderPartial::DynamicNamed { .. } => return None,
    })
}

/// The controller's convention view directory: the class name minus its
/// `Controller` suffix, snake-cased (`HomeController` → `home`). Matches
/// the `dir` component of that controller's view names and each view's
/// `resource_dir`, so a dynamic-partial pool keyed by dir lines up with
/// the rendering view.
fn controller_view_dir(name: &ClassId) -> String {
    let s = name.0.as_str();
    snake_case(s.strip_suffix("Controller").unwrap_or(s))
}

/// One pooled candidate partial for a dynamic-render ivar: the name a
/// controller assigns plus the `locals:` sub-hash of the options form
/// (empty for bare-string assigns). Locals keep only the value shapes a
/// dispatch arm can re-express — ivar reads (threaded into the rendering
/// view's closure) and literals; any other shape is dropped and the
/// declared local falls to its header default.
#[derive(Clone)]
pub(crate) struct DynPoolEntry {
    pub(crate) name: String,
    pub(crate) locals: Vec<(Symbol, Expr)>,
}

/// For each `(view-dir, ivar)`, the partial options a controller assigns
/// to `@<ivar>` — the pool a `render partial: @<ivar>` can resolve to at
/// runtime. Collected from every action body's `@x = "literal"` /
/// `@x = {partial: "literal", …}` writes. Only consulted when a view
/// actually renders `@<ivar>` dynamically, so over-collection (every
/// string ivar, not just the rendered ones) is inert. Empty for the blog
/// (no such assignments → no dynamic-partial dispatch anywhere).
pub(crate) fn dynamic_partial_pools(
    controllers: &[crate::dialect::Controller],
) -> crate::det::HashMap<(String, Symbol), Vec<DynPoolEntry>> {
    use std::collections::BTreeMap;
    use crate::det::HashMap;
    let mut acc: HashMap<(String, Symbol), BTreeMap<String, Vec<(Symbol, Expr)>>> =
        HashMap::default();
    for c in controllers {
        let dir = controller_view_dir(&c.name);
        for action in c.actions() {
            collect_ivar_str_assigns(&action.body, &dir, &mut acc);
        }
    }
    acc.into_iter()
        .map(|(k, m)| {
            (
                k,
                m.into_iter()
                    .map(|(name, locals)| DynPoolEntry { name, locals })
                    .collect(),
            )
        })
        .collect()
}

/// Map each strict-locals partial to its FULL declared locals (record
/// first, then the keyword tail). Keyed by the same ViewKey space as
/// `partial_name_to_key`, so a render site resolving a partial name can
/// look up whether the target declares strict locals, which closure
/// ivars to suppress, and which names it binds by keyword. Consumers
/// skip index 0 (the positional record) when binding keywords.
/// The local a block render hands a partial its captured body in, when
/// the partial's record slot holds its record (it reads it, or declares
/// strict locals): a keyword of a strict-locals partial that yields
/// (`strict_locals_by_key`), else a `locals:` key of each block render
/// (`render_locals_keys`). Its `yield` reads it (`partial::emit_yield`).
pub(crate) const YIELD_BODY: &str = "yield_body";
/// Synthetic optional positional slot 0 synthesized for `(**attrs)`-only
/// (or form-stripped) strict-locals partials so every `StrictLocalsContract`
/// has a non-empty `named` slice and never collides with `yield_body`.
pub(crate) const SYNTH_KWREST_REC: &str = "_rh_rec";

/// Lowered strict-locals contract for a partial, shared between def emission
/// (`build_library_class`) and all render call-site forwarders (`partial.rs`).
#[derive(Clone, Debug)]
pub(super) struct StrictLocalsContract {
    /// Non-empty list: positional slot 0 (`named[0]`, possibly `SYNTH_KWREST_REC`)
    /// followed by keyword locals (`named[1..]`, including `YIELD_BODY` if yielding).
    pub(super) named: Vec<Param>,
    /// Trailing `**kwrest` parameter name, if declared.
    pub(super) kwrest: Option<Symbol>,
    /// Compile-time bound `form_local` stripped when `builder.is_none()`.
    pub(super) stripped_form_local: Option<Symbol>,
    /// Exact set of parse-time header-declared local names (from `View::header_strict_locals`).
    pub(super) header_declared: crate::det::HashSet<Symbol>,
    /// Whether `request_context_views` includes this partial.
    pub(super) active_request_ctx: bool,
}

/// Centralized internal keys that must never be forwarded into a `**kwrest`
/// catch-all on either literal or splat call sites:
/// 1. `_rh_rec` (`SYNTH_KWREST_REC`)
/// 2. `yield_body` (`YIELD_BODY`)
/// 3. Active request-context names (`action_name`, `controller_name`, `path_parameters`)
///    ONLY when `active_request_ctx` is true AND the callee did NOT user-declare that name
/// 4. Compile-time stripped `form_local` (`contract.stripped_form_local`)
pub(super) fn internal_excluded_keys(contract: &StrictLocalsContract) -> crate::det::HashSet<Symbol> {
    let mut out = crate::det::HashSet::default();
    out.insert(Symbol::from(SYNTH_KWREST_REC));
    out.insert(Symbol::from(YIELD_BODY));
    if contract.active_request_ctx {
        for name in ["action_name", "controller_name", "path_parameters"] {
            if !contract.named.iter().any(|p| p.name.as_str() == name) {
                out.insert(Symbol::from(name));
            }
        }
    }
    if let Some(fl) = &contract.stripped_form_local {
        out.insert(fl.clone());
    }
    out
}

fn strict_locals_by_key(
    views: &[View],
    library_classes: &[crate::dialect::LibraryClass],
) -> crate::det::HashMap<ViewKey, StrictLocalsContract> {
    let stems = PartialStems::of(views);
    let bindings = partial_form_bindings(views, library_classes);
    let request_context = request_context_views(views);
    let mut out: crate::det::HashMap<ViewKey, StrictLocalsContract> = crate::det::HashMap::default();
    // Any format that yields gives every format the keyword: a caller binds it by the shared key.
    let yielding: crate::det::HashSet<ViewKey> = views
        .iter()
        .filter(|v| v.strict_locals.is_some() && yields_body(&v.body))
        .filter_map(|v| view_key_of(v, &stems))
        .collect();
    for v in views {
        let Some(sl) = v.strict_locals.as_ref() else { continue };
        let Some(key) = view_key_of(v, &stems) else { continue };
        let stripped_form_local = bindings
            .get(&key)
            .filter(|b| b.builder.is_none())
            .map(|b| Symbol::from(b.form_local.as_str()));
        let mut named: Vec<Param> = sl
            .iter()
            .filter(|p| stripped_form_local.as_ref() != Some(&p.name))
            .cloned()
            .collect();
        if named.is_empty() && v.strict_kwrest.is_some() {
            named.push(Param::with_default(Symbol::from(SYNTH_KWREST_REC), nil_lit()));
        }
        // Not an empty contract: the definition skips strict lowering for one, and a caller reading it as strict would bind nothing.
        if !named.is_empty() {
            let header_declared: crate::det::HashSet<Symbol> =
                v.header_strict_locals.iter().cloned().collect();
            let active_request_ctx = request_context.contains(v.name.as_str());
            out.insert(
                key,
                StrictLocalsContract {
                    named,
                    kwrest: v.strict_kwrest.clone(),
                    stripped_form_local,
                    header_declared,
                    active_request_ctx,
                },
            );
        }
    }
    for (key, contract) in out.iter_mut() {
        if yielding.contains(key)
            && !contract.named.iter().any(|p| p.name.as_str() == YIELD_BODY)
        {
            contract
                .named
                .push(Param::keyword(Symbol::from(YIELD_BODY), Some(nil_lit())));
        }
    }
    out
}

/// Whether a view body has a bare `yield` (no arguments): a partial that
/// renders its caller's block.
pub(crate) fn yields_body(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Yield { args } if args.is_empty()) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || yields_body(c));
    found
}

/// A partial body that yields and never reads its record local `record`:
/// the record slot can carry the yielded markup.
pub(crate) fn carries_yield(body: &Expr, record: &str) -> bool {
    !record.is_empty() && yields_body(body) && !reads_local(body, record)
}

/// Whether a raw view body reads the local `name`: bare, as a call with
/// no arguments, or as `local_assigns[:name]` (this runs before
/// `rewrite_local_assigns_to_locals`).
pub(crate) fn reads_local(e: &Expr, name: &str) -> bool {
    let hit = match &*e.node {
        ExprNode::Var { name: n, .. } => n.as_str() == name,
        ExprNode::Send { recv: None, method, args, .. } => method.as_str() == name && args.is_empty(),
        _ => false,
    } || local_assigns_key(e).is_some_and(|key| key == name);
    let mut found = hit;
    e.node.for_each_child(&mut |c| found = found || reads_local(c, name));
    found
}

/// The partials that carry their yielded markup in the record slot,
/// keyed like `strict_locals_by_key`: every format of the partial
/// (`_card.html.erb`, `_card.text.erb` share one key) yields and never
/// reads its effective record local (`carries_yield`).
fn yielding_partials(
    views: &[View],
    element_locals: &crate::det::HashMap<ViewKey, String>,
    known_models: &[String],
) -> crate::det::HashSet<ViewKey> {
    let stems = PartialStems::of(views);
    let mut carries: crate::det::HashMap<ViewKey, bool> = crate::det::HashMap::default();
    for v in views.iter().filter(|v| split_view_name(v.name.as_str()).1.starts_with('_')) {
        let Some(key) = view_key_of(v, &stems) else { continue };
        // A strict-locals partial's first slot is its declared local, which
        // `check` keeps from carrying a block (it refuses the render).
        let this = v.strict_locals.is_none()
            && carries_yield(&v.body, &effective_record_arg(v, element_locals, known_models, &stems));
        let all = carries.entry(key).or_insert(true);
        *all = *all && this;
    }
    carries.into_iter().filter(|(_, all)| *all).map(|(k, _)| k).collect()
}

/// The view names of the partials that carry their yield in the record
/// slot (`yielding_partials`), each with that slot's local, for
/// `analyze::diagnostics`, which refuses a block render to any other
/// partial or one that also passes that local.
pub(crate) fn yield_carrying_partials(app: &crate::App) -> crate::det::HashMap<String, String> {
    let known_models: Vec<String> = app.models.iter().map(|m| m.name.0.as_str().to_string()).collect();
    let element_locals = collection_element_locals(&app.views, app);
    let keys = yielding_partials(&app.views, &element_locals, &known_models);
    let stems = PartialStems::of(&app.views);
    app.views
        .iter()
        .filter(|v| view_key_of(v, &stems).is_some_and(|k| keys.contains(&k)))
        .map(|v| (v.name.as_str().to_string(), effective_record_arg(v, &element_locals, &known_models, &stems)))
        .collect()
}

fn collect_ivar_str_assigns(
    e: &Expr,
    dir: &str,
    acc: &mut crate::det::HashMap<
        (String, Symbol),
        std::collections::BTreeMap<String, Vec<(Symbol, Expr)>>,
    >,
) {
    if let ExprNode::Assign { target: LValue::Ivar { name }, value } = &*e.node {
        if let Some(entry) = partial_options_from_assign_value(name, value) {
            let slot = acc
                .entry((dir.to_string(), name.clone()))
                .or_default()
                .entry(entry.name)
                .or_default();
            // Several actions can assign the same partial name; merge
            // their locals, first-seen value winning per local name.
            for (k, v) in entry.locals {
                if !slot.iter().any(|(n, _)| n == &k) {
                    slot.push((k, v));
                }
            }
        }
    }
    e.node.for_each_child(&mut |c| collect_ivar_str_assigns(c, dir, acc));
}

/// The partial options a controller assigns to a dynamic-render ivar
/// (`@above`/`@below`), in either shape upstream lobsters uses:
/// the bare string (`@above = "stories/subnav"`) or the options-hash
/// (`@above = {partial: "stories/subnav", locals: {…}}`). The `locals:`
/// sub-hash keeps symbol-keyed ivar-read and literal values — the shapes
/// a dispatch arm can rebind (`{tag: @tag}` reads as the threaded `tag`
/// local at the arm); any other value shape is dropped and that local
/// falls to the partial's header default.
/// The ivar a controller stores a computed `locals:` value in for the
/// view to read (`@above = {partial: "newest_by_user", locals:
/// {newest_by_user: by_user}}` stores `by_user` in `@above_newest_by_user`);
/// `emit::ruby::library`'s collapse of the assignment writes it.
pub(crate) fn dynamic_local_ivar(ivar: &Symbol, local: &Symbol) -> Symbol {
    Symbol::from(format!("{}_{}", ivar.as_str(), local.as_str()))
}

/// The partial a Hash that is nothing but render options names: symbol keys
/// drawn exactly from `partial:` and `locals:`, with a String literal
/// `partial:`. `emit::ruby::library` puts that name in the Hash's place.
pub(crate) fn render_options_name(value: &Expr) -> Option<String> {
    let ExprNode::Hash { entries, .. } = &*value.node else { return None };
    let mut name = None;
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
        match (key.as_str(), &*v.node) {
            ("partial", ExprNode::Lit { value: Literal::Str { value: s } }) => name = Some(s.clone()),
            ("locals", _) => {}
            _ => return None,
        }
    }
    name
}

fn render_options_ivars(controllers: &[crate::dialect::Controller]) -> crate::det::HashMap<Symbol, bool> {
    fn scan(e: &Expr, named: &mut crate::det::HashMap<Symbol, bool>, other: &mut crate::det::HashSet<Symbol>) {
        if let ExprNode::Assign { target: LValue::Ivar { name }, value } = &*e.node {
            if render_options_name(value).is_some() {
                named.insert(name.clone(), true);
            } else if !matches!(&*value.node, ExprNode::Lit { .. }) {
                other.insert(name.clone());
            }
        }
        e.node.for_each_child(&mut |c| scan(c, named, other));
    }
    let (mut named, mut other) = Default::default();
    for action in controllers.iter().flat_map(|c| c.actions()) {
        scan(&action.body, &mut named, &mut other);
    }
    for (name, all) in &mut named {
        *all = !other.contains(name);
    }
    named
}

/// `ty` with the Hash of render options as the String that replaces it; `untyped` where another value may be a Hash too.
fn collapsed_options_ty(ty: &crate::ty::Ty, all: bool) -> crate::ty::Ty {
    use crate::ty::Ty;
    let mut kept: Vec<Ty> = Vec::new();
    for t in match ty {
        Ty::Union { variants } => &variants[..],
        t => std::slice::from_ref(t),
    } {
        let t = match t {
            Ty::Hash { .. } if !all => return Ty::Untyped,
            Ty::Hash { .. } => Ty::Str,
            t => t.clone(),
        };
        if !kept.contains(&t) {
            kept.push(t);
        }
    }
    match kept.len() {
        1 => kept.remove(0),
        _ => Ty::Union { variants: kept.into() },
    }
}

fn partial_options_from_assign_value(ivar: &Symbol, value: &Expr) -> Option<DynPoolEntry> {
    match &*value.node {
        ExprNode::Lit { value: Literal::Str { value: s } } => {
            Some(DynPoolEntry { name: s.as_str().to_string(), locals: Vec::new() })
        }
        ExprNode::Hash { entries, .. } => {
            let name = entries.iter().find_map(|(k, v)| {
                let is_partial = matches!(
                    &*k.node,
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "partial"
                );
                match (is_partial, &*v.node) {
                    (true, ExprNode::Lit { value: Literal::Str { value: s } }) => {
                        Some(s.as_str().to_string())
                    }
                    _ => None,
                }
            })?;
            let locals = entries
                .iter()
                .find_map(|(k, v)| {
                    let is_locals = matches!(
                        &*k.node,
                        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "locals"
                    );
                    match (is_locals, &*v.node) {
                        (true, ExprNode::Hash { entries: locals_entries, .. }) => Some(
                            locals_entries
                                .iter()
                                .filter_map(|(lk, lv)| {
                                    let lname = match &*lk.node {
                                        ExprNode::Lit { value: Literal::Sym { value } } => {
                                            value.clone()
                                        }
                                        _ => return None,
                                    };
                                    // Not dropped when computed (a local, a call): the controller keeps it in an ivar of its own.
                                    let value = if matches!(&*lv.node, ExprNode::Ivar { .. } | ExprNode::Lit { .. }) {
                                        lv.clone()
                                    } else {
                                        Expr::new(lv.span, ExprNode::Ivar { name: dynamic_local_ivar(ivar, &lname) })
                                    };
                                    Some((lname, value))
                                })
                                .collect::<Vec<_>>(),
                        ),
                        _ => None,
                    }
                })
                .unwrap_or_default();
            Some(DynPoolEntry { name, locals })
        }
        _ => None,
    }
}

/// The render-graph edges a view's DYNAMIC partials contribute, plus the
/// ivars the pool entries' `locals:` values read: for each `render
/// partial: @<ivar>` in the body, every pooled name for `(dir, ivar)`
/// resolves to a partial ViewKey (so the closure fixpoint folds each
/// candidate's ivar needs into the rendering view), and each ivar-valued
/// local (`locals: {tag: @tag}`) is a read of the rendering view too —
/// the dispatch arm rebinds it onto the partial's declared local.
fn dynamic_render_edges(
    body: &Expr,
    dir: &str,
    pools: &crate::det::HashMap<(String, Symbol), Vec<DynPoolEntry>>,
    stems: &PartialStems,
) -> (Vec<ViewKey>, Vec<Symbol>) {
    let mut keys = Vec::new();
    let mut locals_ivars = Vec::new();
    collect_dynamic_edges(body, dir, pools, stems, &mut keys, &mut locals_ivars);
    (keys, locals_ivars)
}

fn collect_dynamic_edges(
    e: &Expr,
    dir: &str,
    pools: &crate::det::HashMap<(String, Symbol), Vec<DynPoolEntry>>,
    stems: &PartialStems,
    keys: &mut Vec<ViewKey>,
    locals_ivars: &mut Vec<Symbol>,
) {
    if let ExprNode::Send { recv, method, args, block, .. } = &*e.node {
        if let Some(crate::lower::view::RenderPartial::DynamicNamed { ivar, .. }) =
            crate::lower::view::classify_render_partial(
                recv.as_ref(),
                method.as_str(),
                args,
                block.as_ref(),
                &|_| true,
                &|n| pools.contains_key(&(dir.to_string(), Symbol::from(n))),
            )
        {
            if let Some(entries) = pools.get(&(dir.to_string(), Symbol::from(ivar))) {
                for entry in entries {
                    keys.push(partial_name_to_key(&entry.name, dir, stems));
                    for (_, v) in &entry.locals {
                        if let ExprNode::Ivar { name } = &*v.node {
                            locals_ivars.push(name.clone());
                        }
                    }
                }
            }
        }
    }
    e.node.for_each_child(&mut |c| {
        collect_dynamic_edges(c, dir, pools, stems, keys, locals_ivars)
    });
}

/// The instance variables an action view READS, in first-seen order.
/// This is the view↔controller contract: an action view's parameters are
/// exactly these ivars and the controller passes `@<name>` for each, so a
/// multi-ivar template (home/index reads @stories, @page, …) gets them
/// all — not just one convention-named record. Computed on the ORIGINAL
/// view body (before `rewrite_ivars_to_locals`) and by the controller
/// render rewrite on the same body, so both sides agree on the list/order.
pub(crate) fn view_read_ivars(body: &Expr) -> Vec<Symbol> {
    let mut seen: std::collections::BTreeSet<Symbol> = Default::default();
    let mut out: Vec<Symbol> = Vec::new();
    collect_read_ivars(body, &mut seen, &mut out);
    out
}

fn collect_read_ivars(
    e: &Expr,
    seen: &mut std::collections::BTreeSet<Symbol>,
    out: &mut Vec<Symbol>,
) {
    if let ExprNode::Ivar { name } = &*e.node {
        if seen.insert(name.clone()) {
            out.push(name.clone());
        }
    }
    e.node.for_each_child(&mut |c| collect_read_ivars(c, seen, out));
}

/// Type for a single read-ivar param by name: `@articles`/`@stories`
/// (plural, singularize-camelizes to a known model) → `Array[Model]`;
/// `@article`/`@story` (singular known model) → `Model`; anything else
/// (`@page`, `@root_path`, …) → `Untyped`. Mirrors the convention typing
/// `build_view_signature` applies to the single arg, but per-ivar.
/// Type for a partial's declared local: the analyzer's render-site fact
/// when it has one, else the name-based convention guess.
///
/// Ordering is deliberate. `ivar_ty` resolves a NAME to a model
/// (`user` → `User`, `stories` → `Array[Story]`), which covers the
/// overwhelming majority of Rails locals and is what every target has
/// been emitting. It cannot cover a local whose name isn't a model —
/// lobsters' `new_message`, bound from a `@new_message` the controller
/// set to `Message.new` — and those silently became `untyped`. The
/// analyzer already knew the type from the render site, so consult it,
/// but only where the convention yields nothing: preferring the
/// render-site type outright would let one loosely-typed call site
/// widen a param that the naming convention types correctly today,
/// which is a much larger blast radius across seven targets than this
/// gap warrants.
fn declared_local_ty(
    view: &View,
    name: &str,
    known_models: &[String],
    app: &App,
) -> crate::ty::Ty {
    let by_name = ivar_ty(name, known_models);
    let at_render = app
        .partial_local_types
        .get(&view.name)
        .and_then(|locals| locals.get(&Symbol::from(name)))
        .filter(|t| !matches!(t, crate::ty::Ty::Untyped))
        .filter(|t| !mentions_relation(t))
        .cloned();
    // The name is a convention; a render site handing a String is a
    // fact, and it wins over that convention. lobsters' `helpers/
    // _link_post` names its URL local `link` — which is also a model.
    if let Some(ty) = at_render.as_ref().filter(|t| matches!(t, crate::ty::Ty::Str) || holds_no_record(t)) {
        return ty.clone();
    }
    if !matches!(by_name, crate::ty::Ty::Untyped) {
        return by_name;
    }
    at_render.unwrap_or(by_name)
}

/// A threaded closure ivar's param type: the naming convention first,
/// as for a declared local ([`declared_local_ty`]), and where it yields
/// nothing, the type the analyzer computed for that ivar in this view
/// (`App::view_ivar_types`). lobsters' story page threads
/// `@merged_stories` — `[@story, @story.merged_stories.….includes(…)]
/// .flatten`, an `Array[Story]` — whose NAME singularizes to no model,
/// so the param was `untyped` and every read inside the loop
/// (`ms.comments.build`) was gradual.
fn closure_ivar_ty(view: &View, name: &str, known_models: &[String], lx: &ViewLowerCtx) -> crate::ty::Ty {
    let collapsed = lx.render_options_ivars.get(&Symbol::from(name));
    let from_controller = lx
        .app
        .view_ivar_types
        .get(&view.name)
        .and_then(|ivars| ivars.get(&Symbol::from(name)))
        .map(|t| match collapsed {
            Some(all) => collapsed_options_ty(t, *all),
            None => t.clone(),
        })
        .filter(|t| !matches!(t, crate::ty::Ty::Untyped | crate::ty::Ty::Var { .. }))
        .filter(|t| !mentions_relation(t));
    // Mirror `declared_local_ty`: a controller assigning a scalar (String,
    // Integer, etc.) to an ivar whose name happens to match a model
    // (`@tag = Card.normalize_tag(...)` when a `Tag` model also exists),
    // or a Hash or a list of either (`@cards = loans.map { |l| { n: l.name } }`),
    // is a fact that wins over the name-based convention guess.
    if let Some(ty) = from_controller.as_ref().filter(|t| is_scalar(t.peel_nilable()) || holds_no_record(t)) {
        return ty.clone();
    }
    let by_name = ivar_ty(name, known_models);
    if !matches!(by_name, crate::ty::Ty::Untyped) {
        return by_name;
    }
    from_controller.unwrap_or(by_name)
}

/// What the controller left in an ivar of a template, where that is a Hash or a list no model's record is in.
pub(crate) fn ivar_without_records(app: &App, view: &Symbol, name: &str) -> Option<crate::ty::Ty> {
    let ty = app.view_ivar_types.get(view)?.get(&Symbol::from(name))?;
    (holds_no_record(ty) && !mentions_relation(ty)).then(|| ty.clone())
}

fn is_scalar(ty: &crate::ty::Ty) -> bool {
    use crate::ty::Ty;
    matches!(ty, Ty::Str | Ty::Int | Ty::Float | Ty::Bool | Ty::Sym)
}

/// A Hash, or a list whose elements are known and are no records: `@cards` named for a model, and holding none.
fn holds_no_record(ty: &crate::ty::Ty) -> bool {
    use crate::ty::Ty;
    // Not decided by an element left untyped, which the name may still tell.
    fn plain(ty: &Ty) -> bool {
        match ty {
            Ty::Hash { .. } => true,
            Ty::Array { elem } => plain(elem),
            Ty::Tuple { elems } => !elems.is_empty() && elems.iter().all(plain),
            Ty::Union { variants } => variants.iter().any(|v| plain(v)) && variants.iter().all(|v| matches!(v, Ty::Nil) || plain(v)),
            ty => is_scalar(ty),
        }
    }
    match ty.peel_nilable() {
        Ty::Hash { .. } => true,
        Ty::Array { elem } => plain(elem),
        // `[]` on one path, and the list on another.
        Ty::Union { variants } => {
            let empty = |v: &Ty| matches!(v, Ty::Array { elem } if matches!(&**elem, Ty::Var { .. }));
            variants.iter().any(holds_no_record) && variants.iter().all(|v| matches!(v, Ty::Nil) || empty(v) || holds_no_record(v))
        }
        _ => false,
    }
}

/// Does this type mention an unspecialized `Relation`? Such a type is
/// not emittable — a `Relation` reaching emit is the "chains must
/// specialize to SQL first" gap, and stamping one into a signature
/// renders a placeholder class name that no target defines. `untyped`
/// is strictly better there, so the render-site fact is declined.
fn mentions_relation(ty: &crate::ty::Ty) -> bool {
    use crate::ty::Ty;
    match ty {
        Ty::Relation { .. } => true,
        Ty::Array { elem } => mentions_relation(elem),
        Ty::Union { variants } => variants.iter().any(mentions_relation),
        _ => false,
    }
}

/// This view's ivars the analyzer typed `String` (or `String?`) (`App::view_ivar_types`).
fn view_str_ivars(app: &App, view_name: &Symbol) -> crate::det::HashSet<String> {
    app.view_ivar_types
        .get(view_name)
        .map(|ivars| {
            ivars
                .iter()
                .filter(|(_, ty)| matches!(ty.peel_nilable(), crate::ty::Ty::Str))
                .map(|(name, _)| name.as_str().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// This view's ivar name → model snake-singular, for every ivar the
/// analyzer typed as a model class (`App::view_ivar_types`), or as one or
/// nil (`find_by`, `first`, `last`). The singular is what Rails'
/// `param_key` yields, so a form built on `@edit_user` names its fields
/// `user[...]` the way Rails does. Ivars whose type is anything else (a
/// collection, a scalar, untyped) are left out — the caller falls back to
/// its own convention.
///
/// Each entry is keyed by the ivar's name and by the local the body
/// rewrite reads it as (`ivar_local_names`: `@class` → `class_`), since
/// the readers see either. The second map holds the same keys for the
/// ivars that may be nil: a form names its fields after the model either
/// way, but a cache key must not call the record's `cache_key_with_version`
/// (`walker::is_record`).
fn view_ivar_models(
    app: &App,
    view_name: &Symbol,
    locals: &IvarLocals,
) -> (crate::det::HashMap<String, String>, crate::det::HashSet<String>) {
    let mut models = crate::det::HashMap::default();
    let mut nilable = crate::det::HashSet::default();
    let Some(ivars) = app.view_ivar_types.get(view_name) else {
        return (models, nilable);
    };
    for (name, ty) in ivars.iter() {
        let model_id: Option<&crate::ident::ClassId> = match ty.peel_nilable() {
            crate::ty::Ty::Class { id, .. } => Some(id),
            // When a controller assigns `@request = TimeOffRequest.new(...)`
            // on one path and `@request = invalid.record` (typed
            // `ActiveRecord::Base` / `ApplicationRecord` / `Untyped`) in a
            // `rescue ActiveRecord::RecordInvalid` arm, resolve the single
            // concrete app model class so `form_with model: @request` keeps
            // its real `param_key`.
            crate::ty::Ty::Union { variants } => {
                let mut concrete: Option<&crate::ident::ClassId> = None;
                let mut valid = true;
                for v in variants.iter() {
                    match v {
                        crate::ty::Ty::Nil | crate::ty::Ty::Untyped => {}
                        crate::ty::Ty::Class { id, .. }
                            if matches!(
                                id.0.as_str(),
                                "ActiveRecord::Base" | "ApplicationRecord" | "Object"
                            ) => {}
                        crate::ty::Ty::Class { id, .. }
                            if app.models.iter().any(|m| m.name == *id) =>
                        {
                            if let Some(prev) = concrete {
                                if prev != id {
                                    valid = false;
                                    break;
                                }
                            } else {
                                concrete = Some(id);
                            }
                        }
                        _ => {
                            valid = false;
                            break;
                        }
                    }
                }
                if valid { concrete } else { None }
            }
            _ => None,
        };
        let Some(id) = model_id else { continue };
        let model = app.model_param_key(id.0.as_str());
        for key in [name.as_str().to_string(), ivar_local(locals, name.as_str())] {
            if !matches!(ty, crate::ty::Ty::Class { .. }) {
                nilable.insert(key.clone());
            }
            models.insert(key, model.clone());
        }
    }
    (models, nilable)
}

pub(crate) fn ivar_ty(name: &str, known_models: &[String]) -> crate::ty::Ty {
    use crate::ty::Ty;
    let cam = camelize_path(&crate::naming::singularize_last(name));
    if known_models.iter().any(|m| m == &cam) {
        let model = Ty::Class {
            id: crate::ident::ClassId(crate::ident::Symbol::from(cam.as_str())),
            args: vec![].into(),
        };
        if crate::naming::singularize(name) != name {
            Ty::Array { elem: std::sync::Arc::new(model) }
        } else {
            model
        }
    } else {
        Ty::Untyped
    }
}

/// [`record_arg_ty`], unless the render sites hand the partial another model's record: `calendars/_event`, given a
/// collection of events, takes an `Event`, and declared a `Calendar` it answered 500 on Spinel (#1594).
pub(crate) fn partial_record_ty(
    app: &App,
    view: &Symbol,
    arg: &str,
    dir: &str,
    is_layout: bool,
    known_models: &[String],
) -> crate::ty::Ty {
    use crate::ty::Ty;
    let by_dir = record_arg_ty(dir, is_layout, known_models);
    let Ty::Class { id: dir_model, .. } = &by_dir else { return by_dir };
    if app.views.iter().any(|v| v.name == *view && v.any_record) {
        return Ty::Untyped;
    }
    // Not where the local is named for that model too: the render sites' types hold only the last site's.
    if ivar_ty(arg, known_models) == by_dir {
        return by_dir;
    }
    let handed = app.partial_local_types.get(view).and_then(|locals| locals.get(&Symbol::from(arg)));
    let Some(Ty::Class { id, .. }) = handed.map(Ty::peel_nilable) else { return by_dir };
    // Not a subclass's record, which the directory's model already covers.
    let mut ancestor = Some(id);
    let mut depth = 0;
    while let Some(class) = ancestor
        && depth < 32
    {
        if class == dir_model {
            return by_dir;
        }
        ancestor = app.models.iter().find(|m| m.name == *class).and_then(|m| m.parent.as_ref());
        depth += 1;
    }
    if known_models.iter().any(|m| m == id.0.as_str()) {
        Ty::Class { id: id.clone(), args: vec![].into() }
    } else {
        by_dir
    }
}

/// Type of a partial/layout's record arg: a layout's `body` is the
/// rendered-HTML String; a partial's record is the singular model for its
/// directory (`stories/_listdetail` → `Story`), else Untyped.
pub(crate) fn record_arg_ty(dir: &str, is_layout: bool, known_models: &[String]) -> crate::ty::Ty {
    use crate::ty::Ty;
    if is_layout {
        return Ty::Str;
    }
    let model_class = camelize_path(&crate::naming::singularize_last(dir));
    // Not Active Storage's own records, whose partials an app can override
    // without declaring the model: Action Text renders an app's
    // `active_storage/blobs/_blob` with the `ActionText::Attachment`
    // (`project::apply_content_layout`), and a `has_many_attached`
    // collection's `attachments` are `ActiveStorage::ManyAttachment`s. Their
    // records stay untyped.
    // Nor the join-row model lowering adds for `has_many_attached`: it is in `known_models`, not what a row is.
    if known_models.iter().any(|m| m == &model_class) && !model_class.starts_with("ActiveStorage::") {
        Ty::Class {
            id: crate::ident::ClassId(crate::ident::Symbol::from(model_class.as_str())),
            args: vec![].into(),
        }
    } else {
        Ty::Untyped
    }
}

/// Build a view method's `Ty::Fn` from its typed primary params (record
/// arg and/or threaded ivars) followed by the nullable extra params
/// (notice/alert/action_name/…).
/// A trailing extra's type: nullable, and a String except for the request's
/// path parameters (`ActionController::Base#path_parameters`), which the
/// `url_for` options lowering recalls segments from.
fn extra_param_ty(name: &str) -> crate::ty::Ty {
    use crate::ty::Ty;
    if local_presence_target(name).is_some() {
        return Ty::Bool;
    }
    let value = if name == "path_parameters" {
        Ty::Hash { key: Ty::Str.into(), value: Ty::Str.into() }
    } else {
        Ty::Str
    };
    Ty::Union { variants: vec![value, Ty::Nil].into() }
}

pub(crate) fn build_view_signature_from(
    typed: &[(String, crate::ty::Ty)],
    extra_params: &[String],
) -> Option<crate::ty::Ty> {
    use crate::ty::{FnTy, Param as TyParam, ParamKind, Ty};
    if typed.is_empty() && extra_params.is_empty() {
        return None;
    }
    let mut sig_params: Vec<TyParam> = Vec::new();
    for (n, t) in typed {
        sig_params.push(TyParam {
            name: crate::ident::Symbol::from(n.as_str()),
            ty: t.clone().into(),
            kind: ParamKind::Required,
        });
    }
    for n in extra_params {
        sig_params.push(TyParam {
            name: crate::ident::Symbol::from(n.as_str()),
            ty: extra_param_ty(n).into(),
            kind: ParamKind::Optional,
        });
    }
    Some(Ty::Fn(Box::new(FnTy {
        params: sig_params.into(),
        block: None,
        ret: std::sync::Arc::new(Ty::Str),
        effects: crate::effect::EffectSet::default(),
    })))
}

pub(crate) fn infer_view_arg(stem: &str, dir: &str, is_partial: bool, known_models: &[String]) -> String {
    // A hyphenated directory (`product-item`) is no identifier.
    infer_view_arg_raw(stem, dir, is_partial, known_models).replace('-', "_")
}

fn infer_view_arg_raw(stem: &str, dir: &str, is_partial: bool, _known_models: &[String]) -> String {
    if dir.is_empty() {
        return String::new();
    }
    if is_layout_dir(dir, is_partial) {
        return "body".to_string();
    }
    if is_partial {
        return singularize(last_segment(dir));
    }
    match stem {
        "index" => last_segment(dir).to_string(),
        _ => singularize(last_segment(dir)),
    }
}

// ── ivar → local rewrite ─────────────────────────────────────────

/// One view's ivar name → the local that stands for it in the lowered
/// method (`class` → `class_`). See [`ivar_local_names`].
pub(crate) type IvarLocals = crate::det::HashMap<String, String>;

/// Name a local for each of one view's ivars. An ivar keeps its own
/// name unless it is a reserved word, which gets a trailing `_` as in
/// `safe_local` (`@class` → `class_`), and then one more `_` while that
/// name is another ivar of the same set: a view that reads `@class` and
/// `@class_` takes `class__` and `class_`, not `class_` twice (#753).
///
/// Every site where one of the view's ivars becomes a local reads this
/// map — the parameter list, the body rewrite, and the arguments the
/// view passes to the partials it renders — so they agree.
pub(crate) fn ivar_local_names<'a>(ivars: impl IntoIterator<Item = &'a str>) -> IvarLocals {
    let mut names: Vec<&str> = Vec::new();
    for n in ivars {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    let mut taken: crate::det::HashSet<String> =
        names.iter().map(|n| n.to_string()).collect();
    let mut out = IvarLocals::default();
    for n in &names {
        let mut local = crate::naming::safe_local(n);
        if local != *n {
            while taken.contains(&local) {
                local.push('_');
            }
            taken.insert(local.clone());
        }
        out.insert(n.to_string(), local);
    }
    out
}

/// The local `ivar` reads as under `locals`; an ivar the map does not
/// name (a helper body spliced into the view) falls back to
/// `safe_local`.
pub(crate) fn ivar_local(locals: &IvarLocals, ivar: &str) -> String {
    locals.get(ivar).cloned().unwrap_or_else(|| crate::naming::safe_local(ivar))
}

/// The rename map for `view`: its render-tree closure (the ivars its
/// parameters carry) plus every ivar its own body reads or writes.
///
/// `apart` names a partial's locals that a same-named ivar must not read
/// as (`locals_apart_from_ivars`): its record param when that does not
/// stand for the ivar, and the locals its body reads by name. Such an
/// ivar reads as a local of its own (`post_` beside the record `post`),
/// which the partial takes as a closure param like any other.
fn view_ivar_locals(view: &View, closure: &[Symbol], apart: &[String]) -> IvarLocals {
    fn collect<'a>(e: &'a Expr, out: &mut Vec<&'a str>) {
        match &*e.node {
            ExprNode::Ivar { name }
            | ExprNode::Assign { target: LValue::Ivar { name }, .. }
            | ExprNode::OpAssign { target: LValue::Ivar { name }, .. } => out.push(name.as_str()),
            _ => {}
        }
        e.node.for_each_child(&mut |c| collect(c, out));
    }
    let mut names: Vec<&str> = closure.iter().map(|s| s.as_str()).collect();
    collect(&view.body, &mut names);
    let mut locals = ivar_local_names(names);
    let mut apart_owned: Vec<String> = apart.to_vec();
    // An ivar `@account` must not share the local name of a local variable
    // assigned (`account = @account.agent`) or bound as a block parameter
    // (`|account|`) inside the template body, or the local clobbers `@account`
    // for all subsequent `@account` reads in the same view.
    for local_name in view_assigned_or_bound_locals(&view.body) {
        if !apart_owned.iter().any(|n| n == &local_name) {
            apart_owned.push(local_name);
        }
    }
    // An ivar `@tag` must not become a local named `tag` in a template that
    // invokes Rails' `tag` TagBuilder (`tag.meta(...)`, `tag.table(...)`,
    // `tag("div")`), or the local variable shadows the `tag` helper.
    if view_uses_tag_builder(&view.body) && !apart_owned.iter().any(|n| n == "tag") {
        apart_owned.push("tag".to_string());
    }
    let mut taken: crate::det::HashSet<String> =
        locals.values().cloned().chain(apart_owned.iter().map(|n| crate::naming::safe_local(n))).collect();
    for name in &apart_owned {
        let name = crate::naming::safe_local(name);
        if let Some(local) = locals.values_mut().find(|l| **l == name) {
            local.push('_');
            while taken.contains(local.as_str()) {
                local.push('_');
            }
            taken.insert(local.clone());
        }
    }
    locals
}

fn view_assigned_or_bound_locals(expr: &Expr) -> Vec<String> {
    fn walk(e: &Expr, out: &mut Vec<String>) {
        let mut push = |name: &str| {
            if !out.iter().any(|n| n == name) {
                out.push(name.to_string());
            }
        };
        match &*e.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, .. }
            | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
                push(name.as_str());
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Var { name, .. } = t {
                        push(name.as_str());
                    }
                }
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
                for p in params {
                    push(p.as_str());
                }
                if let Some(p) = rest_param {
                    push(p.as_str());
                }
                for p in extra_params {
                    push(p.name.as_str());
                }
                if let Some(p) = block_param {
                    push(p.as_str());
                }
                for p in block_locals {
                    push(p.as_str());
                }
            }
            // `rescue => e` beside the controller's `@e`, which would take the same name.
            ExprNode::BeginRescue { rescues, .. } => {
                rescues.iter().filter_map(|clause| clause.binding.as_ref()).for_each(|name| push(name.as_str()));
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = Vec::new();
    walk(expr, &mut out);
    out
}

fn view_uses_tag_builder(expr: &Expr) -> bool {
    let mut found = false;
    fn walk(e: &Expr, found: &mut bool) {
        if *found {
            return;
        }
        match &*e.node {
            ExprNode::Send { recv: Some(r), .. }
                if matches!(
                    &*r.node,
                    ExprNode::Send { recv: None, method, args, block: None, .. }
                        if method.as_str() == "tag" && args.is_empty()
                ) =>
            {
                *found = true;
                return;
            }
            ExprNode::Send { recv: None, method, args, .. }
                if method.as_str() == "tag" && !args.is_empty() =>
            {
                *found = true;
                return;
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, found));
    }
    walk(expr, &mut found);
    found
}

/// The locals of `view` that their same-named ivars must not read as
/// (`view_ivar_locals`): a convention partial's record param, unless it
/// stands for the ivar (`ivar_record_partials`), and every local the
/// partial reads by name (`partial_local_names`). Rails keeps `@tag` the
/// caller's ivar while `tag` is what the render hands, so the two are
/// two params. `keys` are the `locals:` keys its renders pass.
fn locals_apart_from_ivars(
    view: &View,
    key: &ViewKey,
    record: &str,
    ivar_records: &crate::det::HashSet<ViewKey>,
    keys: Option<&[String]>,
) -> Vec<String> {
    let is_partial = split_view_name(view.name.as_str()).1.starts_with('_');
    if !is_partial {
        return Vec::new();
    }
    if view.strict_locals.is_some() {
        // Keep every declared strict local (including `**kwrest`) separate from
        // a same-named `@ivar` read (e.g. a yield-specialized layout partial
        // declaring `filter: nil` whose block reads `@filter`), matching Rails
        // where locals and ivars live in distinct namespaces.
        return view.strict_local_names().map(|n| n.as_str().to_string()).collect();
    }
    let mut apart = partial_local_names(view, record, keys.unwrap_or_default());
    if !ivar_records.contains(key) && !apart.iter().any(|n| n == record) {
        apart.push(record.to_string());
    }
    apart
}

/// The locals `view`'s body reads by name: a `local_assigns[:tag]`, a
/// `defined?(tag)`, a reserved-word local, and a bare `tag` that is its
/// `record` or a key some render hands it (`keys`).
fn partial_local_names(view: &View, record: &str, keys: &[String]) -> Vec<String> {
    fn walk(e: &Expr, record: &str, keys: &[String], out: &mut Vec<String>) {
        let name = match &*e.node {
            ExprNode::Var { name, .. } if crate::naming::is_reserved_local(name.as_str()) => {
                Some(name.as_str().to_string())
            }
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                let m = method.as_str();
                (m == record || keys.iter().any(|k| k == m)).then(|| m.to_string())
            }
            ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "defined?" && args.len() == 1 => {
                match &*args[0].node {
                    ExprNode::Var { name, .. } => Some(name.as_str().to_string()),
                    _ => None,
                }
            }
            _ => local_assigns_key(e),
        };
        if let Some(n) = name.filter(|n| !out.contains(n)) {
            out.push(n);
        }
        e.node.for_each_child(&mut |c| walk(c, record, keys, out));
    }
    let mut out = Vec::new();
    walk(&view.body, record, keys, &mut out);
    out
}

/// Rewrite every `@ivar` read (and Ivar-LValue assign) under `expr`
/// into a bare `Var` named by `locals`. The inferred view arg + any
/// extra params resolve to those rewritten Vars in the emitted body.
pub(super) fn rewrite_ivars_to_locals(expr: &Expr, locals: &IvarLocals) -> Expr {
    let r = |e: &Expr| rewrite_ivars_to_locals(e, locals);
    let new_node = match &*expr.node {
        ExprNode::Ivar { name } => ExprNode::Var {
            id: VarId(0),
            name: Symbol::from(ivar_local(locals, name.as_str())),
        },
        // An ivar ASSIGNMENT is left as one. A template that writes
        // `@page_title` is writing the view context Rails shares with
        // the layout and every helper mixed into it — the local this
        // used to produce was read by nothing, so campfire's
        // `<title>` said "Campfire" on every page while
        // `rooms/show.html.erb` set it to the room's name one frame
        // earlier. `walker::walk_stmt` splits it into the local (so a
        // later read in the SAME template still resolves) plus the
        // write-through the emit routes to the controller seam that
        // already answers the helper-side READ.
        ExprNode::Assign { target: LValue::Ivar { name }, value } => ExprNode::Assign {
            target: LValue::Ivar { name: name.clone() },
            value: r(value),
        },
        ExprNode::Assign { target, value } => ExprNode::Assign {
            target: rewrite_lvalue(target, locals),
            value: r(value),
        },
        ExprNode::Send { recv, method, args, block, parenthesized } => ExprNode::Send {
            recv: recv.as_ref().map(r),
            method: method.clone(),
            args: args.iter().map(r).collect(),
            block: block.as_ref().map(r),
            parenthesized: *parenthesized,
        },
        ExprNode::Seq { exprs } => ExprNode::Seq {
            exprs: exprs.iter().map(r).collect(),
        },
        ExprNode::If { cond, then_branch, else_branch } => ExprNode::If {
            cond: r(cond),
            then_branch: r(then_branch),
            else_branch: r(else_branch),
        },
        ExprNode::BoolOp { op, surface, left, right } => ExprNode::BoolOp {
            op: *op,
            surface: *surface,
            left: r(left),
            right: r(right),
        },
        ExprNode::Array { elements, style } => ExprNode::Array {
            elements: elements.iter().map(r).collect(),
            style: *style,
        },
        ExprNode::Hash { entries, kwargs } => ExprNode::Hash {
            entries: entries
                .iter()
                .map(|(k, v)| (r(k), r(v)))
                .collect(),
            kwargs: *kwargs,
        },
        ExprNode::Lambda { rest_param, extra_params, params, block_param, block_locals, body, block_style } => ExprNode::Lambda { rest_param: rest_param.clone(),
            // A default (`|label = @page_title|`) reads the view local too.
            extra_params: extra_params
                .iter()
                .map(|p| {
                    let mut p = p.clone();
                    p.default = p.default.as_ref().map(r);
                    p
                })
                .collect(),
            params: params.clone(),
            block_param: block_param.clone(),
            block_locals: block_locals.clone(),
            body: r(body),
            block_style: *block_style,
        },
        ExprNode::StringInterp { parts } => ExprNode::StringInterp {
            parts: parts
                .iter()
                .map(|p| match p {
                    InterpPart::Text { value } => InterpPart::Text { value: value.clone() },
                    InterpPart::Expr { expr } => InterpPart::Expr {
                        expr: r(expr),
                    },
                })
                .collect(),
        },
        // Template-level `<% while subtree %>` bodies (lobsters' users
        // tree) and `<% x ||= … %>` statements read ivars too — without
        // these arms an `@ivar` inside survives to the emitted module,
        // where no ivar exists.
        ExprNode::While { cond, body, until_form } => ExprNode::While {
            cond: r(cond),
            body: r(body),
            until_form: *until_form,
        },
        ExprNode::OpAssign { target, op, value } => ExprNode::OpAssign {
            target: rewrite_lvalue(target, locals),
            op: *op,
            value: r(value),
        },
        // Not a verbatim clone: `case`/`when` arms (lobsters' search parse tree) read ivars too.
        other => {
            let mut node = other.clone();
            node.for_each_child_mut(&mut |c| *c = r(c));
            node
        }
    };
    let mut out = Expr::new(expr.span, new_node);
    // `@article.class::STATES` stays a path (`expr::CONST_PATH`).
    out.decisions |= expr.decisions & crate::expr::CONST_PATH;
    // A grounded `iso8601` (`to_rfc3339`) stays one: the Ruby emit prints `iso8601` by this flag.
    out.decisions |= expr.decisions & crate::expr::GROUNDED_TIME_FORMAT;
    out.decisions |= expr.decisions & crate::expr::APP_HELPER_CALL;
    // A `**opts` argument the keyword lowering made positional stays a
    // splat on the Ruby emit (`expr::ERASED_KEYWORD_SPLAT`).
    out.decisions |= expr.decisions & crate::expr::ERASED_KEYWORD_SPLAT;
    // A `try` fallback guard stays on its `&&`. The bit shares its value with other node kinds' flags.
    if matches!(&*expr.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, .. }) {
        out.decisions |= expr.decisions & crate::expr::TRY_FALLBACK_GUARD;
    }
    // Not a fresh, untyped node: the i18n lowering's `[]` names and values are typed `Array[String]`
    out.ty = expr.ty.clone();
    out.set_hint(*expr.hint());
    out
}

fn rewrite_lvalue(lv: &LValue, locals: &IvarLocals) -> LValue {
    let r = |e: &Expr| rewrite_ivars_to_locals(e, locals);
    match lv {
        LValue::Var { id, name } => LValue::Var { id: *id, name: name.clone() },
        LValue::Ivar { name } => LValue::Var {
            id: VarId(0),
            name: Symbol::from(ivar_local(locals, name.as_str())),
        },
        LValue::Attr { recv, name } => LValue::Attr {
            recv: r(recv),
            name: name.clone(),
        },
        LValue::Index { recv, index } => LValue::Index {
            recv: r(recv),
            index: r(index),
        },
        LValue::Const { path } => LValue::Const { path: path.clone() },
    }
}

/// Rewrite every `Send(None, :defined?, [Var(name)])` under `expr` to
/// `Send(Send(Var(name), :nil?, []), :!, [])` — i.e., `!name.nil?`.
/// Post-order walk: rewrite children first, then test the current
/// node so nested `defined?` (rare in ERB) lower bottom-up.
///
/// The author's intent in writing `defined?(name)` in a partial is
/// "is the (optional) local `name` present"; once `name` is collected
/// as a nullable parameter (default `nil`) by `collect_extra_params`,
/// the nil-check captures the same semantics. Downstream emitters
/// then handle a plain Send chain instead of needing target-specific
/// `defined?` keyword knowledge.
/// `local_assigns[:name]` → the bare local `name`.
///
/// Rails' `local_assigns` is the hash of locals a partial was actually
/// rendered with, and indexing it is how a template reads an OPTIONAL
/// local without a NameError on the ones no caller passed. The lowering
/// already models an optional local as a nil-default parameter — the very
/// thing `defined?(name)` marks — so the read IS that parameter.
///
/// Left alone, `local_assigns` has nothing to resolve to in a module
/// function and took the page down with a NameError; campfire's
/// `rooms/layouts/_new` reads a `view_transition_name` no call site
/// passes, which is exactly the case the spelling exists for.
///
/// A reserved-word local read (`binding.local_variable_get(:for)`, which
/// ingest turns into the local `for`) is the same kind of read.
///
/// The read uses the name that the partial's `def` binds. A keyword
/// local (`keywords`, the strict locals after the first) keeps its name,
/// because callers pass it by that name. Every other local is a
/// positional param named by `safe_local` (`for` → `for_`).
pub(crate) const LOCAL_PRESENCE_PREFIX: &str = "__rh_la_has_";

pub(crate) fn local_presence_target(name: &str) -> Option<&str> {
    name.strip_prefix(LOCAL_PRESENCE_PREFIX)
}

fn local_assigns_presence_keys(body: &Expr) -> Vec<String> {
    fn collect(e: &Expr, out: &mut std::collections::BTreeSet<String>) {
        if let Some(LocalAssignsRead::Key(name) | LocalAssignsRead::Fetch(name, _)) =
            classify_local_assigns_read(e)
        {
            out.insert(name);
        }
        e.node.for_each_child(&mut |c| collect(c, out));
    }
    let mut keys = std::collections::BTreeSet::new();
    collect(body, &mut keys);
    keys.into_iter().collect()
}

fn append_local_assigns_presence_extras(extras: &mut Vec<String>, body: &Expr) {
    for key in local_assigns_presence_keys(body) {
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if !extras.iter().any(|e| local_key_of(extras, e) == key.as_str()) {
            continue;
        }
        let pres = format!("{LOCAL_PRESENCE_PREFIX}{key}");
        if !extras.contains(&pres) {
            extras.push(pres);
        }
    }
}

pub(crate) fn rewrite_local_assigns_to_locals(expr: &mut Expr, keywords: &[&str]) {
    let empty: crate::det::HashMap<&str, &str> = crate::det::HashMap::default();
    rewrite_local_assigns_to_locals_with_map(expr, keywords, &empty, &empty);
}

fn rewrite_local_assigns_to_locals_with_map(
    expr: &mut Expr,
    keywords: &[&str],
    overrides: &crate::det::HashMap<&str, &str>,
    presence_map: &crate::det::HashMap<&str, &str>,
) {
    fn collect_local_assigns_and_writes(
        e: &Expr,
        la_keys: &mut std::collections::BTreeSet<String>,
        writes: &mut crate::det::HashSet<String>,
        all_vars: &mut crate::det::HashSet<String>,
    ) {
        if let Some(k) = local_assigns_key(e) {
            la_keys.insert(k);
        }
        match &*e.node {
            ExprNode::Var { name, .. } => {
                all_vars.insert(name.as_str().to_string());
            }
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
                if let LValue::Var { name, .. } = target {
                    writes.insert(name.as_str().to_string());
                    all_vars.insert(name.as_str().to_string());
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for target in targets {
                    if let LValue::Var { name, .. } = target {
                        writes.insert(name.as_str().to_string());
                        all_vars.insert(name.as_str().to_string());
                    }
                }
            }
            ExprNode::Lambda { .. } => crate::expr::lambda_names(e, |name| {
                writes.insert(name.as_str().to_string());
                all_vars.insert(name.as_str().to_string());
            }),
            _ => {}
        }
        e.node.for_each_child(&mut |c| collect_local_assigns_and_writes(c, la_keys, writes, all_vars));
    }

    let mut la_keys = std::collections::BTreeSet::new();
    let mut writes = crate::det::HashSet::default();
    let mut all_vars = crate::det::HashSet::default();
    collect_local_assigns_and_writes(expr, &mut la_keys, &mut writes, &mut all_vars);

    let local_name_for = |name: &str| -> String {
        if let Some(ident) = overrides.get(name) {
            (*ident).to_string()
        } else if keywords.contains(&name) {
            name.to_string()
        } else {
            crate::naming::safe_local(name)
        }
    };

    // If the template both reads `local_assigns[:x]` and reassigns local `x = ...`
    // in its body, snapshot the incoming parameter into a collision-free local at
    // entry so `local_assigns[:x]` keeps reading the caller-supplied value.
    let mut snapshots: crate::det::HashMap<String, String> = crate::det::HashMap::default();
    let mut prelude: Vec<Expr> = Vec::new();
    for key in &la_keys {
        let param_local = local_name_for(key);
        if writes.contains(&param_local) {
            let mut snap = format!("__rh_la_{param_local}");
            while all_vars.contains(&snap) {
                snap.push('_');
            }
            all_vars.insert(snap.clone());
            prelude.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Var { id: VarId(0), name: Symbol::from(snap.as_str()) },
                    value: Expr::new(
                        Span::synthetic(),
                        ExprNode::Var { id: VarId(0), name: Symbol::from(param_local.as_str()) },
                    ),
                },
            ));
            snapshots.insert(key.clone(), snap);
        }
    }

    fn walk(
        expr: &mut Expr,
        keywords: &[&str],
        overrides: &crate::det::HashMap<&str, &str>,
        presence_map: &crate::det::HashMap<&str, &str>,
        snapshots: &crate::det::HashMap<String, String>,
    ) {
        expr.node
            .for_each_child_mut(&mut |c| walk(c, keywords, overrides, presence_map, snapshots));
        let param_var = |name: &str, span: Span, use_snapshot: bool| {
            let local = if use_snapshot && let Some(snap) = snapshots.get(name) {
                snap.clone()
            } else if let Some(ident) = overrides.get(name) {
                (*ident).to_string()
            } else if keywords.contains(&name) {
                name.to_string()
            } else {
                crate::naming::safe_local(name)
            };
            Expr::new(span, ExprNode::Var { id: VarId(0), name: Symbol::from(local) })
        };
        if let Some(read) = classify_local_assigns_read(expr) {
            let span = expr.span;
            match read {
                LocalAssignsRead::Index(name) => {
                    *expr = param_var(&name, span, true);
                    return;
                }
                LocalAssignsRead::Key(name) => {
                    if let Some(pres) = presence_map.get(name.as_str()) {
                        *expr = Expr::new(
                            span,
                            ExprNode::Var { id: VarId(0), name: Symbol::from(*pres) },
                        );
                        return;
                    }
                    let var = param_var(&name, span, true);
                    let is_nil = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(var),
                            method: Symbol::from("nil?"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    );
                    *expr = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(is_nil),
                            method: Symbol::from("!"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    );
                    return;
                }
                LocalAssignsRead::Fetch(name, default) => {
                    let var = param_var(&name, span, true);
                    if let Some(pres) = presence_map.get(name.as_str()) {
                        *expr = Expr::new(
                            span,
                            ExprNode::If {
                                cond: Expr::new(
                                    span,
                                    ExprNode::Var { id: VarId(0), name: Symbol::from(*pres) },
                                ),
                                then_branch: var,
                                else_branch: default,
                            },
                        );
                        return;
                    }
                    let is_nil = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(var.clone()),
                            method: Symbol::from("nil?"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    );
                    *expr = Expr::new(
                        span,
                        ExprNode::If {
                            cond: is_nil,
                            then_branch: default,
                            else_branch: var,
                        },
                    );
                    return;
                }
            }
        }
        let reserved_read = match &*expr.node {
            ExprNode::Var { name, .. } if crate::naming::is_reserved_local(name.as_str()) => {
                Some(name.as_str().to_string())
            }
            _ => None,
        };
        if let Some(name) = reserved_read {
            *expr = param_var(&name, expr.span, false);
        }
    }

    walk(expr, keywords, overrides, presence_map, &snapshots);

    if !prelude.is_empty() {
        let original = std::mem::replace(expr, nil_lit());
        let span = original.span;
        match *original.node {
            ExprNode::Seq { exprs } => {
                prelude.extend(exprs);
                *expr = Expr::new(span, ExprNode::Seq { exprs: prelude });
            }
            _ => {
                prelude.push(original);
                *expr = Expr::new(span, ExprNode::Seq { exprs: prelude });
            }
        }
    }
}

/// Convert an arbitrary literal `locals:` key (e.g. `"display-name"`, `"123"`,
/// `"class"`) into a valid Ruby local variable identifier while keeping the raw
/// key in `template_local_map` for `local_assigns[raw]` lookups.
fn valid_local_ident(raw: &str) -> String {
    let mut s = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            s.push(ch);
        } else {
            s.push('_');
        }
    }
    if s.is_empty() {
        s.push_str("_local");
    } else if !s.as_bytes()[0].is_ascii_lowercase() && s.as_bytes()[0] != b'_' {
        s.insert(0, '_');
    }
    crate::naming::safe_local(&s)
}

/// Collect local variable names referenced or bound by assignments/blocks/rescues
/// in a view body so the output accumulator never collides with a template local.
fn collect_view_local_bindings(expr: &Expr) -> crate::det::HashSet<String> {
    let mut out = crate::det::HashSet::default();
    fn walk(e: &Expr, out: &mut crate::det::HashSet<String>) {
        match &*e.node {
            ExprNode::Var { name, .. } => {
                out.insert(name.as_str().to_string());
            }
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
                if let crate::expr::LValue::Var { name, .. } = target {
                    out.insert(name.as_str().to_string());
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for target in targets {
                    if let crate::expr::LValue::Var { name, .. } = target {
                        out.insert(name.as_str().to_string());
                    }
                }
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
                for p in params {
                    out.insert(p.as_str().to_string());
                }
                if let Some(r) = rest_param {
                    out.insert(r.as_str().to_string());
                }
                for p in extra_params {
                    if !p.name.as_str().is_empty() {
                        out.insert(p.name.as_str().to_string());
                    }
                }
                if let Some(b) = block_param {
                    out.insert(b.as_str().to_string());
                }
                for l in block_locals {
                    out.insert(l.as_str().to_string());
                }
            }
            ExprNode::BeginRescue { rescues, .. } => {
                for r in rescues {
                    if let Some(b) = &r.binding {
                        out.insert(b.as_str().to_string());
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    walk(expr, &mut out);
    out
}

/// Rewrite bare unparenthesized implicit-self reads of `bare_name` when an
/// explicit template local was allocated under a distinct identifier
/// (`local_ident`). When `fallback` is `Some((presence_ident, implicit_ident))`
/// (non-strict template colliding with flash/context), select `local_ident` when
/// `presence_ident` is true (preserving explicit `nil`) and fall back to
/// `implicit_ident` only when omitted.
fn rewrite_colliding_template_local_reads(
    expr: &mut Expr,
    bare_name: &str,
    local_ident: &str,
    fallback: Option<(&str, &str)>,
) {
    expr.node.for_each_child_mut(&mut |c| {
        rewrite_colliding_template_local_reads(c, bare_name, local_ident, fallback);
    });
    let matches_bare = matches!(
        &*expr.node,
        ExprNode::Send { recv: None, method, args, block: None, parenthesized: false, .. }
            if args.is_empty() && method.as_str() == bare_name
    );
    if !matches_bare {
        return;
    }
    let span = expr.span;
    let local_var = Expr::new(
        span,
        ExprNode::Var { id: VarId(0), name: Symbol::from(local_ident) },
    );
    *expr = match fallback {
        None => local_var,
        Some((presence_ident, implicit_ident)) => Expr::new(
            span,
            ExprNode::If {
                cond: Expr::new(
                    span,
                    ExprNode::Var { id: VarId(0), name: Symbol::from(presence_ident) },
                ),
                then_branch: local_var,
                else_branch: Expr::new(
                    span,
                    ExprNode::Var { id: VarId(0), name: Symbol::from(implicit_ident) },
                ),
            },
        ),
    };
}

enum LocalAssignsRead {
    Index(String),
    Key(String),
    Fetch(String, Expr),
}

fn is_local_assigns_recv(recv: &Expr) -> bool {
    match &*recv.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            method.as_str() == "local_assigns" && args.is_empty()
        }
        ExprNode::Var { name, .. } => name.as_str() == "local_assigns",
        _ => false,
    }
}

fn literal_local_key(arg: &Expr) -> Option<String> {
    match &*arg.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    }
}

fn classify_local_assigns_read(expr: &Expr) -> Option<LocalAssignsRead> {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*expr.node else {
        return None;
    };
    if !is_local_assigns_recv(recv) {
        return None;
    }
    match (method.as_str(), args.as_slice(), block) {
        // Not a String key, which the Hash of locals has none of.
        ("dig", [key], None) => match &*key.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(LocalAssignsRead::Index(value.as_str().to_string())),
            _ => None,
        },
        ("[]" | "fetch", [key], None) => Some(LocalAssignsRead::Index(literal_local_key(key)?)),
        ("key?" | "has_key?" | "include?", [key], None) => {
            Some(LocalAssignsRead::Key(literal_local_key(key)?))
        }
        ("fetch", [key, default], None) => {
            Some(LocalAssignsRead::Fetch(literal_local_key(key)?, default.clone()))
        }
        ("fetch", [key], Some(blk)) => {
            let ExprNode::Lambda { params, extra_params, rest_param: None, block_param: None, body, .. } = &*blk.node else {
                return None;
            };
            if !params.is_empty() || !extra_params.is_empty() {
                return None;
            }
            Some(LocalAssignsRead::Fetch(literal_local_key(key)?, body.clone()))
        }
        _ => None,
    }
}

/// The local a `local_assigns[:name]` / `local_assigns.fetch(:name, ...)` /
/// `local_assigns.key?(:name)` read names. `None` for a computed key — there
/// is no static parameter to resolve that to.
pub(crate) fn local_assigns_key(expr: &Expr) -> Option<String> {
    match classify_local_assigns_read(expr)? {
        LocalAssignsRead::Index(name)
        | LocalAssignsRead::Key(name)
        | LocalAssignsRead::Fetch(name, _) => Some(name),
    }
}

fn rewrite_defined_to_nil_check(expr: &mut Expr) {
    // Recurse into children first.
    match &mut *expr.node {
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
        ExprNode::ForwardKeywordsWithPairs { entries } => {
            for (key, value) in entries {
                rewrite_defined_to_nil_check(key);
                rewrite_defined_to_nil_check(value);
            }
        }
        ExprNode::Hash { entries, .. } => {
            for (k, v) in entries {
                rewrite_defined_to_nil_check(k);
                rewrite_defined_to_nil_check(v);
            }
        }
        ExprNode::Array { elements, .. } => {
            for el in elements {
                rewrite_defined_to_nil_check(el);
            }
        }
        ExprNode::StringInterp { parts } => {
            for part in parts {
                if let InterpPart::Expr { expr } = part {
                    rewrite_defined_to_nil_check(expr);
                }
            }
        }
        ExprNode::BoolOp { left, right, .. } => {
            rewrite_defined_to_nil_check(left);
            rewrite_defined_to_nil_check(right);
        }
        ExprNode::Let { value, body, .. } => {
            rewrite_defined_to_nil_check(value);
            rewrite_defined_to_nil_check(body);
        }
        ExprNode::Lambda { body, .. } => rewrite_defined_to_nil_check(body),
        ExprNode::MethodRef { recv, .. } => {
            if let Some(r) = recv {
                rewrite_defined_to_nil_check(r);
            }
        }
        ExprNode::Apply { fun, args, block } => {
            rewrite_defined_to_nil_check(fun);
            for a in args {
                rewrite_defined_to_nil_check(a);
            }
            if let Some(b) = block {
                rewrite_defined_to_nil_check(b);
            }
        }
        ExprNode::Send { recv, args, block, .. } => {
            if let Some(r) = recv {
                rewrite_defined_to_nil_check(r);
            }
            for a in args {
                rewrite_defined_to_nil_check(a);
            }
            if let Some(b) = block {
                rewrite_defined_to_nil_check(b);
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            rewrite_defined_to_nil_check(cond);
            rewrite_defined_to_nil_check(then_branch);
            rewrite_defined_to_nil_check(else_branch);
        }
        ExprNode::Case { scrutinee, arms } => {
            rewrite_defined_to_nil_check(scrutinee);
            for arm in arms {
                if let Some(g) = arm.guard.as_mut() {
                    rewrite_defined_to_nil_check(g);
                }
                rewrite_defined_to_nil_check(&mut arm.body);
            }
        }
        ExprNode::CaseMatch { scrutinee, arms, else_body } => {
            rewrite_defined_to_nil_check(scrutinee);
            for arm in arms {
                arm.pattern.for_each_expr_mut(&mut |e| rewrite_defined_to_nil_check(e));
                if let Some((_, g)) = arm.guard.as_mut() {
                    rewrite_defined_to_nil_check(g);
                }
                rewrite_defined_to_nil_check(&mut arm.body);
            }
            if let Some(e) = else_body {
                rewrite_defined_to_nil_check(e);
            }
        }
        ExprNode::MatchPredicate { value, pattern } | ExprNode::MatchRequired { value, pattern } => {
            rewrite_defined_to_nil_check(value);
            pattern.for_each_expr_mut(&mut |e| rewrite_defined_to_nil_check(e));
        }
        ExprNode::Seq { exprs } => {
            for e in exprs {
                rewrite_defined_to_nil_check(e);
            }
        }
        ExprNode::Assign { target, value }
        | ExprNode::OpAssign { target, value, .. } => {
            rewrite_defined_to_nil_check(value);
            if let LValue::Attr { recv, .. } = target {
                rewrite_defined_to_nil_check(recv);
            }
            if let LValue::Index { recv, index } = target {
                rewrite_defined_to_nil_check(recv);
                rewrite_defined_to_nil_check(index);
            }
        }
        ExprNode::Yield { args } => {
            for a in args {
                rewrite_defined_to_nil_check(a);
            }
        }
        ExprNode::Raise { value } => rewrite_defined_to_nil_check(value),
        ExprNode::RescueModifier { expr, fallback } => {
            rewrite_defined_to_nil_check(expr);
            rewrite_defined_to_nil_check(fallback);
        }
        ExprNode::Return { value } => rewrite_defined_to_nil_check(value),
        ExprNode::Super { args, .. } => {
            if let Some(arglist) = args {
                for a in arglist {
                    rewrite_defined_to_nil_check(a);
                }
            }
        }
        ExprNode::Next { value } | ExprNode::Break { value } => {
            if let Some(v) = value {
                rewrite_defined_to_nil_check(v);
            }
        }
        ExprNode::Splat { value } | ExprNode::KeywordSplat { value } => {
            rewrite_defined_to_nil_check(value)
        }
        ExprNode::MultiAssign { value, .. } => rewrite_defined_to_nil_check(value),
        ExprNode::While { cond, body, .. } => {
            rewrite_defined_to_nil_check(cond);
            rewrite_defined_to_nil_check(body);
        }
        ExprNode::Range { begin, end, .. } => {
            if let Some(b) = begin {
                rewrite_defined_to_nil_check(b);
            }
            if let Some(e) = end {
                rewrite_defined_to_nil_check(e);
            }
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            rewrite_defined_to_nil_check(body);
            for r in rescues {
                rewrite_defined_to_nil_check(&mut r.body);
            }
            if let Some(eb) = else_branch {
                rewrite_defined_to_nil_check(eb);
            }
            if let Some(en) = ensure {
                rewrite_defined_to_nil_check(en);
            }
        }
        ExprNode::Cast { value, .. } => rewrite_defined_to_nil_check(value),
    }

    // Now test the current node. Match `Send(None, :defined?,
    // [Var(name)])` exactly.
    let is_defined_send = matches!(
        &*expr.node,
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "defined?"
                && args.len() == 1
                && matches!(&*args[0].node, ExprNode::Var { .. })
    );
    if !is_defined_send {
        return;
    }
    // Extract the inner Var and synthesize `!var.nil?`.
    let var_expr = if let ExprNode::Send { args, .. } = &*expr.node {
        args[0].clone()
    } else {
        return;
    };
    let span = expr.span;
    let nil_check = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(var_expr),
            method: Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: true,
        },
    );
    expr.node = Box::new(ExprNode::Send {
        recv: Some(nil_check),
        method: Symbol::from("!"),
        args: vec![],
        block: None,
        parenthesized: false,
    });
}

// ── FormBuilder binding ──────────────────────────────────────────

/// Per-form_with state threaded through the inner block walk so
/// `form.label`/`form.text_field` macro-expansion can synthesize
/// the right attribute names and record-attribute reads at lower
/// time. Populated by `form_with::emit_form_with_inline` when
/// entering the block; consumed by
/// `form_builder::emit_form_builder_inline` when a `form.X` Send is
/// encountered during the walk.
#[derive(Clone)]
pub(super) struct FormBuilderBinding {
    /// The block param name (e.g. "form" from `do |form|`). The
    /// walker matches a `Send { recv: Some(Var(form_param)), … }`
    /// against this to detect macro-call sites.
    pub(super) form_param: String,
    /// Form-prefix string used in `<input name="<model_name>[…]">`
    /// and `<label for="<model_name>_<field>">`. Derived from the
    /// resource dir's singular (or the child class's name for the
    /// polymorphic-array nested-resource form).
    pub(super) model_name: String,
    /// Full class identity for metadata; independent of the field prefix.
    pub(super) model_class: Option<String>,
    /// Local Var to dispatch attribute readers on (e.g. `article` →
    /// `article.title` for the value attr). For simple `model: <var>`
    /// shapes this reuses the source local; for complex shapes
    /// (`model: Comment.new`, `model: [parent, Class.new]`) the
    /// inline expansion synthesizes a fresh `<form_param>_record`
    /// local at form_with entry and stores its name here.
    pub(super) record_var: Symbol,
    /// Local Var holding the form method Symbol (`:patch` or `:post`).
    /// Synthesized as `<form_param>_method` at form_with entry.
    /// `form.submit`'s default-text expansion reads this to choose
    /// "Update X" (patch) vs "Create X" (post).
    pub(super) form_method_var: Symbol,
    /// `form_with namespace:` — Rails prefixes every generated id with
    /// it (`edit_user_user_username`) so two forms for the same record
    /// on one page don't collide. Field NAMES are untouched. Empty for
    /// the common un-namespaced form.
    pub(super) id_prefix: String,
    /// Dynamic `form_with namespace: expr` when the prefix is a runtime
    /// expression rather than a String/Symbol literal.
    pub(super) id_prefix_expr: Option<Expr>,
    /// A `scope:` form with no record (`form_for :filter, url: ...`): its
    /// fields are named under the scope but read no attributes.
    pub(super) recordless: bool,
    /// True when the bound record expression may evaluate to `false` or `nil`
    /// at runtime (e.g. `form_with model: dependent || false, scope: :dependent`),
    /// so field reads and error checks must guard truthiness before indexing.
    pub(super) may_be_falsy: bool,
    /// The stock fields the form's own builder defines again, which run on it rather than inline.
    pub(super) overridden: crate::det::HashSet<String>,
    /// The form's `builder:` class when it overrides a stock field, which a `fields_for` inside builds again.
    pub(super) builder: Option<Expr>,
    /// Rails' `nested_child_index` counters of this builder, one per has_many its `fields_for` calls count over.
    pub(super) child_counters: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

/// The builder scope's walked body after its child counters start at -1: declared before the scope's first statement,
/// not at the first `fields_for`, which a branch may skip.
pub(super) fn walk_counting(body: &Expr, ctx: &ViewCtx) -> Vec<Expr> {
    let walked = walk_body(body, &ctx.inlined());
    let Some(binding) = ctx.form_records.last() else { return walked };
    let counters = binding.child_counters.borrow();
    let mut out: Vec<Expr> = counters.iter().map(|name| Expr::new(Span::synthetic(), ExprNode::Assign {
        target: LValue::Var { id: VarId(0), name: Symbol::from(name.as_str()) },
        value: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: -1 } }),
    })).collect();
    out.extend(walked);
    out
}

impl FormBuilderBinding {
    /// No record to read values from: an unnamed form is `form_with url:`'s, but for one given a record (`fields_for "", @book`).
    pub(super) fn valueless(&self) -> bool {
        self.recordless || self.model_name.is_empty() && self.model_class.is_none()
    }

    pub(super) fn metadata_class<'a>(&'a self, ctx: &'a ViewCtx) -> Option<&'a str> {
        self.model_class.as_deref().or_else(|| {
            // A nested field prefix is not a model identity. In particular,
            // do not recover the parent's metadata for an unknown child.
            if self.model_name.contains('[') { None } else { ctx.i18n.model_class(&self.model_name) }
        })
    }
}

/// The `id` Rails generates for a form field: the namespace prefix (when
/// the form declared one), the object name, and the field, joined by
/// underscores. A model-less form ids by field alone.
pub(super) fn field_id(id_prefix: &str, model_name: &str, field: &str) -> String {
    let sanitized = sanitize_object_name(model_name);
    let mut parts: Vec<&str> = Vec::with_capacity(3);
    if !id_prefix.is_empty() {
        parts.push(id_prefix);
    }
    if !sanitized.is_empty() {
        parts.push(&sanitized);
    }
    parts.push(field);
    parts.join("_")
}

/// Rails' `Tags::Base#sanitized_object_name`: the object NAME carries
/// brackets (`account[settings]` after a `fields_for`), the `id` may
/// not, so every character that is not id-legal becomes `_` and a
/// trailing `_` is dropped — `account[settings]` → `account_settings`,
/// which is exactly the id Rails renders.
///
/// A no-op for a plain object name, which is every name a form without
/// `fields_for` produces. It exists because the alternative — carrying
/// a second, pre-sanitized name on the binding — makes the two spellings
/// separately assignable, and they are not: Rails DERIVES one from the
/// other, and so does this.
fn sanitize_object_name(name: &str) -> String {
    // Rails: `gsub(/\]\[|[^-a-zA-Z0-9:.]/, "_").sub(/_$/, "")`.
    // Transcribed rather than approximated, both halves load-bearing:
    // the `][` ALTERNATIVE matches first, so a two-level name
    // (`a[b][c]`) collapses that pair to ONE underscore (`a_b_c`, not
    // `a_b__c`), and the trailing trim removes exactly ONE — a name
    // that genuinely ends in `_` keeps the rest.
    let collapsed = name.replace("][", "_");
    let mut out = String::with_capacity(collapsed.len());
    for c in collapsed.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.ends_with('_') {
        out.pop();
    }
    out
}

// ── ViewCtx ──────────────────────────────────────────────────────

#[derive(Clone)]
pub(super) struct ViewCtx {
    /// The body walked is a block the emitted view keeps as a block, so its `next` and `break` stay its own.
    pub(super) in_kept_block: bool,
    pub(super) locals: Vec<String>,
    /// The `locals` that are only a closure ivar under its local name
    /// (`@post` threaded in as `post`), not a local Rails binds: the
    /// bare name still calls the method it names (`ViewCtx::binds_local`).
    pub(super) ivar_params: Vec<String>,
    /// Template locals an earlier statement of this body or an enclosing
    /// one assigned (`<% x = "o" %>`), kept apart from `locals` so they
    /// classify as before: a `link_to_if` block parameter of that name
    /// saves and restores it (`walker::emit_link_to_if_block`).
    pub(super) assigned_locals: Vec<String>,
    /// The locals that hold nothing but a `capture`'s markup (`walker::captured_locals`): shown as they are.
    pub(super) captured_locals: std::rc::Rc<Vec<Symbol>>,
    /// Template locals assigned only inside an earlier statement's
    /// nested body (an `if` branch, a `case` arm), which Ruby keeps in
    /// scope after it: a `link_to_if` block parameter of that name is
    /// refused (`walker::link_to_if_params_shadowing_nested_locals`).
    pub(super) nested_assigned_locals: Vec<String>,
    pub(super) arg_name: String,
    pub(super) resource_dir: String,
    /// True only for compiler-synthesized views from `lower::view_calls`
    /// (`View::synthetic_view_call`). Real app templates — even in a folder
    /// named `stream_calls/` or `test_calls/` — stay `false`.
    pub(super) synthetic_view_call: bool,
    /// Controller lookup prefixes attached to synthetic views (`lower::view_calls`),
    /// passed through to `Turbo::Streams::ViewContext.new(..., prefixes: ...)`.
    pub(super) lookup_prefixes: Vec<String>,
    /// Name of the local that accumulates output via `<<`. The
    /// top-level method body uses `io`; inside `form_with do |form|
    /// … end` blocks (and other capture-style helpers) the inner
    /// walk uses a fresh `body` so the captured string can be
    /// returned to the wrapping helper. Threaded through walk_body
    /// → walk_stmt → emit_io_append so every accumulator append
    /// resolves to the right local.
    pub(super) accumulator: String,
    /// FormBuilder bindings active at this scope. Populated when
    /// entering a `form_with` block. The macro-inline form.X
    /// dispatch (form_builder.rs) reads these to expand
    /// `form.text_field :title` into direct HTML accumulation
    /// (`<input name="<model_name>[<field>]" ... value=...>`).
    pub(super) form_records: Vec<FormBuilderBinding>,
    /// Locals known to be nullable — the view's extra_params with a
    /// `nil` default (`notice`, `alert`, …). When a predicate
    /// (`recv.present?`, `recv.empty?`, …) targets one of these,
    /// rewrite to the nil-safe form `!recv.nil? && !recv.empty?` so
    /// the body doesn't NoMethodError when callers omit the kwarg.
    pub(super) nullable_locals: crate::det::HashSet<String>,
    /// Record-reference reader names — every `belongs_to`/`has_one`
    /// association name across the app's models. `rewrite_predicates`
    /// consults this (plus the `_id` suffix) to lower `present?`/`blank?`
    /// on a reference read to the nil test instead of the `empty?` form
    /// (`story.domain.present?` → `!story.domain.nil?`).
    pub(super) reference_reads: std::rc::Rc<crate::det::HashSet<String>>,
    /// ActiveRecord model class names (excluding any that define `empty?` /
    /// `blank?` / `present?`), so `rewrite_predicates` lowers `present?` /
    /// `blank?` on a model-typed local (e.g. `draft.present?`) to a nil check.
    pub(super) model_classes: std::rc::Rc<crate::det::HashSet<String>>,
    /// Single-record association reader name → target-model snake
    /// singular (`reference_target_names`). `emit_url_arg` resolves a
    /// `link_to text, story.user` URL argument polymorphically to
    /// `RouteHelpers.user_path(story.user)` through this.
    pub(super) reference_targets:
        std::rc::Rc<crate::det::HashMap<String, String>>,
    /// Proven singular association targets, keyed by owner class and reader.
    pub(super) nested_record_classes: std::rc::Rc<crate::det::HashMap<(String, String), String>>,
    /// Definitions whose result is html-safe by construction — their
    /// body ends in `.html_safe` (`App::html_safe_method_defs`, recorded
    /// by `lower::html_safe`). A bare interpolation of a call that
    /// resolves to one skips the auto-escape wrap; escaping it would ship
    /// literal `&lt;span&gt;` markup, which is what `hat.to_html_label`
    /// does.
    pub(super) html_safe_methods: std::rc::Rc<HtmlSafeMarks>,
    /// Nilable-scalar reader names through a record: typed_store
    /// attributes with no default (nil when unset). Emptiness
    /// predicates on these get the nil-safe forms (see
    /// `rewrite_predicates`). Empty for apps without the DSL.
    pub(super) nilable_scalar_reads: std::rc::Rc<crate::det::HashSet<String>>,
    /// Snake-singular names of the app's models (`comment`, `story`).
    /// `form_with url: <bare record>` consults this to resolve the
    /// form action polymorphically at COMPILE time (`persisted?` →
    /// member path, else collection path) instead of deferring to the
    /// runtime `url_for`, whose `is_a?`-dispatch shape is
    /// CRuby-overlay-only.
    pub(super) model_singulars: std::rc::Rc<crate::det::HashSet<String>>,
    /// Each class's own model and model superclasses, as their param
    /// keys (`Rooms::Open` → `["room"]`; `Billing::Article` →
    /// `["billing_article"]`, so a `billing_article` local matches it and
    /// a bare `article` does not). A form's record local names a route
    /// for a record only when the record IS that model.
    pub(super) model_lineage: std::rc::Rc<crate::det::HashMap<String, Vec<String>>>,
    /// Snake-singular names of models that OVERRIDE `to_param`
    /// (lobsters' Story→short_id, Domain→domain). The form-action
    /// member arm passes `record.to_param` for these — Rails fills
    /// the `:id` segment from `to_param`, and the route helper's
    /// param is String-typed. Non-slug models pass `record.id`
    /// (Integer param) so strict targets keep a typed scalar.
    pub(super) slug_models: std::rc::Rc<crate::det::HashSet<String>>,
    /// STI base → subclass route stems (`tag_builder::sti_route_stems`).
    pub(super) sti_route_stems: std::rc::Rc<crate::det::HashMap<String, Vec<String>>>,
    /// The STI bases whose forms are named by the row (`tag_builder::sti_named_by_row`).
    pub(super) sti_named_by_row: std::rc::Rc<crate::det::HashMap<String, Vec<(String, String)>>>,
    /// Per-model bool-reader names (`bool_reader_names`): Boolean
    /// columns + bool typed_store attrs. `f.check_box` grounds its
    /// checked state through these (typed ternary instead of the
    /// runtime `checked_box_attr` seam).
    pub(super) bool_readers:
        std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    /// Per-model integer readers (`int_reader_names`): a check box compares their value as Rails does, by `to_i`.
    pub(super) int_readers:
        std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    /// Per-model schema columns holding one value (`scalar_column_names`): a multiple select compares them as Rails'
    /// `Array(value)` does, whole.
    pub(super) column_names: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    pub(super) scalar_columns:
        std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    /// Per-model string columns whose `""` Rails holds too (`kept_empty_column_names`): a field writes it as `value=""`.
    pub(super) kept_empty_columns:
        std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    /// Per-model datetime and date columns (`time_column_names`), whose
    /// stored text `form.datetime_local_field` formats.
    pub(super) time_columns:
        std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    /// Per-model NON-COLUMN attribute readers (`store_reader_names`):
    /// typed_store + `attribute`-DSL names. A form field's value read
    /// routes through the synthesized reader for these instead of the
    /// record's `[]` indexer, which knows only schema columns.
    pub(super) store_readers:
        std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    /// Generated RouteHelpers function names. The form-action
    /// persisted?-ternary emits only the arms whose helper EXISTS
    /// (lobsters' domains has a member route but no collection —
    /// `RouteHelpers.domains_path` would be an undefined method).
    /// Empty in single-view test harnesses → both arms (the
    /// pre-gating shape).
    pub(super) route_helper_names: std::rc::Rc<crate::det::HashSet<String>>,
    /// Methods the app's helper modules define. One named like a route
    /// helper is the method a view's bare call reaches (Rails mixes the
    /// app helpers in above the url helpers), so its arguments are the
    /// app's to read, not a route's to project.
    pub(super) app_helper_names: std::rc::Rc<crate::det::HashSet<String>>,
    /// The methods a gem mixes into `ActionView::Base` (`on_load(:action_view) { include M }`), which a template calls
    /// on a view context at request time.
    pub(super) view_context_helpers: std::rc::Rc<crate::det::HashSet<String>>,
    /// Custom actions contributed to `Turbo::Streams::TagBuilder` via
    /// `ActiveSupport.on_load(:turbo_streams_tag_builder)`.
    pub(super) custom_turbo_stream_actions: std::rc::Rc<crate::det::HashSet<String>>,
    /// The app's `direct` route helpers (`lower::routes::direct_helper_names`).
    /// Their bodies are the blocks the app wrote, which read what they're
    /// handed (campfire's `fresh_user_avatar` reads `user.updated_at`), so
    /// a record reaches them whole.
    pub(super) direct_route_helpers: std::rc::Rc<crate::det::HashSet<String>>,
    /// The app's translations for form labels and submit text.
    pub(super) i18n: std::rc::Rc<crate::i18n::FormI18n>,
    /// Generated RouteHelpers function name -> how many REQUIRED
    /// positionals it takes (`article_path` 1, `articles_path` 0).
    ///
    /// The member arm of a resource form — and every record-in-URL
    /// position — assumes its `<singular>_path` takes an `:id`. A
    /// SINGULAR Rails resource (`resource :account`, `resource
    /// :profile`) breaks that: the member helper is the whole route and
    /// has no dynamic segment, so `RouteHelpers.account_path(account.id)`
    /// is `wrong number of arguments (given 1, expected 0)`. Rails
    /// tolerates the extra argument (its non-optimized `url_for` path
    /// just has nowhere to put it); a generated function does not.
    ///
    /// Empty in single-view test harnesses, where `member_path_call`
    /// keeps the argument — the same "no route table, assume the
    /// pre-gating shape" convention `route_helper_names` uses.
    pub(super) route_helper_arity: std::rc::Rc<crate::det::HashMap<String, usize>>,
    pub(super) route_helper_max_arity: std::rc::Rc<crate::det::HashMap<String, usize>>,
    /// Helper methods that wrap a builder-yielding form helper
    /// (`form_wrapper_helpers`). A call site passing a block is spliced
    /// to the wrapped call so the form-builder macro-inline can see
    /// both halves at once.
    pub(super) form_wrappers: std::rc::Rc<crate::det::HashMap<String, FormWrapperHelper>>,
    /// The stock fields an app builder defines again ([`crate::lower::view::form_builder_overrides`]).
    pub(super) builder_overrides: std::rc::Rc<crate::det::HashMap<String, crate::det::HashSet<String>>>,
    /// `App::hidden_field_autocomplete`: every hidden input carries Rails' `autocomplete="off"`.
    pub(super) hidden_autocomplete: bool,
    /// `crate::lower::view::nested_attribute_associations`: (model, association) → whether it is a collection.
    pub(super) nested_attributes: std::rc::Rc<crate::det::HashMap<(String, String), bool>>,
    /// Begin each `form_with` expansion with the
    /// `ActionView::Base.new.form_with` entry (Ruby family only — see
    /// `form_with::form_with_entry`).
    pub(super) form_with_entry: bool,
    /// Render form-builder fields with a runtime-computed field name via
    /// `ActionView::ViewHelpers.form_builder_field` (CRuby/JRuby only).
    pub(super) dynamic_form_fields: bool,
    /// True when any app class/model/Data defines an instance `def any?`
    /// without defining `def empty?`; keeps untyped `x.any?` calls from
    /// being rewritten to `!x.empty?`.
    pub(super) app_has_custom_any: bool,
    /// True when any app class/model/Data defines an instance `def none?`
    /// without defining `def empty?`; keeps untyped/nominal `x.none?` calls
    /// from being rewritten to `x.empty?`.
    pub(super) app_has_custom_none: bool,
    /// An app class answers `blank?` / `present?` / `presence` itself (`app_has_own_blank`).
    pub(super) app_has_own_blank: bool,
    /// See [`ViewLowerCtx::ground_blank_calls`].
    pub(super) ground_blank_calls: bool,
    pub(super) model_param_keys: std::rc::Rc<crate::det::HashMap<String, String>>,
    /// Stylesheet logical names ingested from `app/assets/stylesheets/`
    /// + `app/assets/builds/`. Used by the `stylesheet_link_tag(:app,
    /// ...)` expansion: a `:app` symbol arg fans out to one call per
    /// stylesheet, mirroring how Rails' Propshaft resolves `:app`.
    pub(super) stylesheets: Vec<String>,
    /// `:all`'s, which are the gems' and those outside `app/assets` too; empty for an app without Propshaft.
    pub(super) every_stylesheet: Vec<String>,
    /// The app's rich-text editor is Lexxy — the `lexxy` gem is in its
    /// Gemfile.lock. Rails' `rich_text_area` then renders one
    /// `<lexxy-editor>` holding the call's block, where Trix renders a
    /// hidden input beside an empty `<trix-editor>` (the gem swaps the
    /// helper; `form_builder::emit_rich_text_area` follows it).
    pub(super) lexxy: bool,
    /// Lexxy renders through Rails' `ActionText::Editor` adapter, which
    /// drops the Trix-era `input="…_trix_input…"` attribute (see
    /// [`lexxy_uses_editor_adapter`]).
    pub(super) lexxy_editor_adapter: bool,
    /// Render-tree ivar closure (`view_ivar_closures`), shared across this
    /// view's scopes. `emit_render_partial` looks up a rendered partial's
    /// needed ivars here and passes them as call-site args (the caller's
    /// own locals — its closure ⊇ the partial's, so it always has them).
    pub(super) partial_ivars: std::rc::Rc<crate::det::HashMap<ViewKey, Vec<Symbol>>>,
    /// A partial's record local where its call sites name one other
    /// than the directory's singular (`collection_element_locals`): an
    /// explicit `locals:` hash binds the record by this name, as the
    /// partial's definition takes it.
    pub(super) partial_record_locals: std::rc::Rc<crate::det::HashMap<ViewKey, String>>,
    /// The partials whose record param stands for its ivar
    /// ([`ivar_record_partials`]): a render passes that ivar in the
    /// record slot. Every other partial takes it as a closure param.
    pub(super) ivar_records: std::rc::Rc<crate::det::HashSet<ViewKey>>,
    /// The formats a render here looks a view up in, in order: this
    /// view's own, as Rails prepends the rendering template's format to
    /// the lookup, then html. `formats:` and the `turbo_stream` builder
    /// replace the list.
    pub(super) formats: Vec<String>,
    /// Every lowered view's key, kind and format (`view_formats`), so a
    /// render can tell which of `formats` its partial or template has a
    /// variant in.
    pub(super) view_formats:
        std::rc::Rc<crate::det::HashSet<(ViewKey, ViewKind, String)>>,
    /// Partials whose body renders a `file_field` (`multipart_partials`).
    /// A `form_with` block that renders one of these is a multipart
    /// form exactly as if the field were in the block itself — Rails'
    /// builder carries the flag across the partial boundary — so
    /// `form_with::block_has_file_field` looks the rendered partial up
    /// here.
    pub(super) multipart_partials: std::rc::Rc<crate::det::HashSet<ViewKey>>,
    /// Dynamic-partial pools, `(view-dir, ivar) -> [pool entries]`
    /// (`dynamic_partial_pools`): each entry is a partial-name literal a
    /// controller assigns plus its options-form `locals:`. `emit_render_
    /// partial` reads this for a `render partial: @<ivar>` DynamicNamed
    /// dispatch: each pooled name resolves to a `Views::X.method` arm,
    /// binding the entry's locals onto a strict-locals target's declared
    /// interface. Empty for apps without dynamic partials (the blog), so
    /// the dispatch never fires.
    pub(super) dyn_pools:
        std::rc::Rc<crate::det::HashMap<(String, Symbol), Vec<DynPoolEntry>>>,
    /// The stem each rendered partial's key and method go by
    /// ([`PartialStems`]).
    pub(super) partial_stems: std::rc::Rc<PartialStems>,
    /// Per-partial extras list (`partial_extras_map`): the trailing
    /// nil-default params (notice/alert/defined?-marked locals) in def
    /// order. `emit_render_partial` binds an explicit `locals:` hash's
    /// values to these positions.
    pub(super) partial_extras:
        std::rc::Rc<crate::det::HashMap<(String, String), Vec<String>>>,
    /// Strict-locals partials → their KEYWORD locals (`strict_locals_by_key`).
    /// `emit_render_partial` consults it to (a) suppress convention
    /// closure-threading for these partials (they take only declared
    /// locals) and (b) emit a provided `locals:` value as a keyword arg
    /// bound by name.
    pub(super) strict_locals:
        std::rc::Rc<crate::det::HashMap<ViewKey, StrictLocalsContract>>,
    /// Partials whose body has a bare `yield` (`yielding_partials`): their
    /// record arg is the yielded markup, a String, so a render with no
    /// block passes "" (Rails' `yield` with no block is nil, rendered as
    /// nothing).
    pub(super) yielding_partials: std::rc::Rc<crate::det::HashSet<ViewKey>>,
    /// This view's record slot carries the yielded markup (a layout, or a
    /// partial in `yielding_partials`). A partial whose `yield` doesn't
    /// read it renders "" there: a block render to it is refused, so it
    /// is only rendered without one, where Rails' `yield` is nil.
    pub(super) record_carries_yield: bool,
    /// THIS view's ivar/local name → model snake-singular, from
    /// `App::view_ivar_types` (`edit_user` → `user`). `form_with model:
    /// @edit_user` names its fields after the record's model exactly as
    /// Rails' `param_key` does; without the fact the name convention
    /// yields nothing and the form falls back to the view directory.
    /// Only names whose type is a KNOWN MODEL appear.
    /// This view's own name (`messages/_message`), the constant half
    /// of a `<% cache %>` key. Two cache sites in different templates
    /// can key on the SAME record — campfire's `_message` and a
    /// `_message` in a turbo-stream refresh both cache `[message,
    /// "presentation-v2"]` — so the site has to be in the key or one
    /// would serve the other's markup. A non-html variant carries its
    /// format (`messages/_message.turbo_stream`,
    /// `fragment_template_path`) for the same reason.
    pub(super) view_name: String,
    pub(super) ivar_models:
        std::rc::Rc<crate::det::HashMap<String, String>>,
    /// The `ivar_models` keys whose ivar may be nil (`view_ivar_models`).
    pub(super) nilable_ivar_models: std::rc::Rc<crate::det::HashSet<String>>,
    /// Full class identities for this view's ivars and partial locals.
    pub(super) record_classes: std::rc::Rc<crate::det::HashMap<String, String>>,
    /// This view's ivars the analyzer typed `String` — markup a
    /// controller rendered ahead (`@message_html = render_to_string …`).
    /// `turbo_stream.append target, @message_html` sends it as given
    /// rather than rendering a partial named after it.
    pub(super) str_ivars: std::rc::Rc<crate::det::HashSet<String>>,
    /// THIS view's ivar → local rename (`view_ivar_locals`). A site
    /// that turns one of the view's ivars into a local (an ivar write
    /// in the template, the closure args of a partial render) reads it
    /// through [`ViewCtx::ivar_local`], so it names the same local the
    /// params and the body rewrite do.
    pub(super) ivar_locals: std::rc::Rc<IvarLocals>,
    /// THIS view's flash params (`flash_params`), `notice` then `alert`,
    /// where they hold the request's flash — what a partial it renders
    /// reads for its own (`locals_extra_args`). A template's and a
    /// layout's always do: the controller and the layout wrap pass the
    /// flash. A partial's do by the same rule one render up, except a
    /// param some render hands a local by its name, which holds that
    /// local there. A strict-locals partial has none, and a block param
    /// or an assigned local of the same name clears it in its scope
    /// (`ViewCtx::shadow_flash`).
    pub(super) own_flash: [Option<String>; 2],
    /// THIS view's locals that hold the rendering template's ivar of the
    /// same name: its closure params, a partial's record among them when
    /// it stands for its ivar ([`ivar_record_partials`]), less any a
    /// block param shadows in its scope (`ViewCtx::with_locals`). Only
    /// these may stand for the ivar a partial it renders reads
    /// (`caller_record_ivar`).
    pub(super) held_ivars: Vec<String>,
    /// Block-scoped locals bound by a template iteration over a non-model
    /// collection (e.g. `@card.tag_list.each do |tag|`), so route helper
    /// lowering does not project them via `.id`/`.to_param` by name alone.
    pub(super) non_model_locals: Vec<String>,
    /// Per-render-method counter for synthetic helper temps (e.g.
    /// `radio_button_tag` single-eval bindings). Shared via `Rc<Cell>` across
    /// cloned sub-contexts of the same render method so sequential or nested
    /// expansions never reuse the same local binding with a different Rust type.
    pub(super) temp_seq: std::rc::Rc<std::cell::Cell<usize>>,
}

/// The app's html-safe-marked definitions (`App::html_safe_method_defs`)
/// with what is needed to find which definition a call resolves to:
/// each class's or module's parent, included modules and own methods,
/// and the names it gets from anything other than a `def`.
#[derive(Default)]
pub(crate) struct HtmlSafeMarks {
    classes: crate::det::HashMap<String, MarkClass>,
    marked: crate::det::HashSet<(String, String, bool)>,
    /// The ones a view calls through their escaped copy (`App::html_safe_twins`).
    twins: crate::det::HashSet<(String, String, bool)>,
    whole: crate::det::HashSet<(String, String, bool)>,
}

#[derive(Default)]
struct MarkClass {
    parent: Option<String>,
    includes: Vec<String>,
    /// `(method, singleton)` for every method the class defines itself.
    defines: crate::det::HashSet<(String, bool)>,
    /// Names a class-body call defines on the class or on a module it
    /// mixes in ahead of its parent: `attr_reader`, `delegate`,
    /// `alias_method`, `define_method`, `store_accessor`, an association's
    /// readers. Read from the call's literal arguments, on either side.
    shadows: crate::det::HashSet<String>,
    /// Modules the class `extend`s, in source order: their instance
    /// methods are the class's singleton methods, ahead of its parent's.
    extends: Vec<String>,
    /// The class prepends a module, mixes in one it computes, evaluates
    /// code into itself (`class_eval`), or defines a method under a name
    /// that isn't a literal: which definition it answers with isn't known
    /// here.
    opaque: bool,
}

/// What a class-body call (`attr_reader :label`, `extend Helpers`) adds
/// to `c`: its literal symbol or string arguments to `shadows`, with
/// `delegate`'s `prefix:` applied and `store`'s `accessors:` read; an
/// extended module to `extends`. A call whose effect can't be read
/// (`prepend`, `include` of a computed module, `class_eval`, a
/// `define_method` or `send` with a computed name) sets `opaque`. A
/// call's block is read as class-body code too (`block_shadows`), with
/// `with_options`' literal options merged into each call in it.
fn macro_shadows(e: &crate::expr::Expr, c: &mut MarkClass) {
    use crate::expr::{ExprNode, Literal};
    let ExprNode::Send { recv, method, args, block, .. } = &*e.node else { return };
    if recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
        return;
    }
    if let Some(b) = block {
        if method.as_str() == "with_options" {
            let mut outer = Vec::new();
            for a in args {
                match &*a.node {
                    ExprNode::Hash { entries, .. } => outer.extend(entries.iter().cloned()),
                    _ => {
                        c.opaque = true;
                        return;
                    }
                }
            }
            block_shadows(b, Some(&outer), c);
            return;
        }
        if is_callback(method.as_str()) {
            callback_block_shadows(b, c);
        } else {
            block_shadows(b, None, c);
        }
    }
    let name = |a: &crate::expr::Expr| match &*a.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    };
    let is_const = |a: &crate::expr::Expr| matches!(&*a.node, ExprNode::Const { .. });
    match method.as_str() {
        "send" | "public_send" | "__send__" => {
            // `send(:attr_reader, :label)` is the call it names, with its
            // block (`send(:with_options, …) { |o| … }`).
            match args.split_first() {
                Some((m, rest)) if name(m).is_some() => {
                    let node = ExprNode::Send {
                        recv: None,
                        method: crate::ident::Symbol::from(name(m).unwrap().as_str()),
                        args: rest.to_vec(),
                        block: block.clone(),
                        parenthesized: true,
                    };
                    macro_shadows(&crate::expr::Expr::new(e.span, node), c);
                }
                _ => c.opaque = true,
            }
            return;
        }
        "prepend" | "class_eval" | "class_exec" | "module_eval" | "module_exec" | "instance_eval" | "instance_exec" => {
            c.opaque = true;
            return;
        }
        "include" => {
            c.opaque |= !args.iter().all(is_const);
            return;
        }
        "extend" => {
            for a in args {
                match &*a.node {
                    ExprNode::Const { path } => c.extends.push(path.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("::")),
                    ExprNode::SelfRef => {}
                    _ => c.opaque = true,
                }
            }
            return;
        }
        "define_method" | "define_singleton_method" if args.first().and_then(name).is_none() => {
            c.opaque = true;
            return;
        }
        "has_secure_password" => {
            let attr = args.first().and_then(name).unwrap_or_else(|| "password".to_string());
            if attr == "password" {
                c.shadows.insert("authenticate".to_string());
            }
            c.shadows.extend([format!("authenticate_{attr}"), format!("{attr}_confirmation"), format!("{attr}_challenge")]);
        }
        _ => {}
    }
    let mut prefix = None;
    for a in args {
        let ExprNode::Hash { entries, .. } = &*a.node else { continue };
        for (k, v) in entries {
            match name(k).as_deref() {
                Some("accessors") => {
                    if let ExprNode::Array { elements, .. } = &*v.node {
                        c.shadows.extend(elements.iter().filter_map(name));
                    }
                }
                Some("prefix") => match &*v.node {
                    ExprNode::Lit { value: Literal::Bool { value: false } } => {}
                    ExprNode::Lit { value: Literal::Bool { value: true } } => {
                        let to = entries.iter().find(|(k, _)| name(k).as_deref() == Some("to")).and_then(|(_, v)| name(v));
                        match to {
                            Some(to) => prefix = Some(to),
                            None => {
                                c.opaque = true;
                                return;
                            }
                        }
                    }
                    _ => match name(v) {
                        Some(p) => prefix = Some(p),
                        None => {
                            c.opaque = true;
                            return;
                        }
                    },
                },
                _ => {}
            }
        }
    }
    for n in args.iter().filter_map(name) {
        if let Some(p) = &prefix {
            c.shadows.insert(format!("{p}_{n}"));
        }
        c.shadows.insert(n);
    }
}

/// A callback or validation macro (`after_create_commit { … }`, `before_save
/// do … end`, `validate do … end`): its block runs on a record, not in the
/// class body.
fn is_callback(method: &str) -> bool {
    ["before_", "after_", "around_"].iter().any(|p| method.starts_with(p)) || matches!(method, "validate" | "validates_each")
}

/// A callback's block is the record's code, run later: a `def` in it
/// defines its name on the class when it runs, so the name shadows; the
/// block's other calls aren't class-body calls.
fn callback_block_shadows(e: &crate::expr::Expr, c: &mut MarkClass) {
    if let Some(d) = e.nested_def() {
        c.shadows.insert(d.name.as_str().to_string());
    }
    e.node.for_each_child(&mut |ch| callback_block_shadows(ch, c));
}

/// What a class-body call's block adds to `c`. Each statement is a call
/// on the block's param, on `self` or on no receiver, read as a
/// class-body call (with `with_options`' entries merged into its options,
/// its own keys winning, as Rails' `OptionMerger` merges them), or a
/// `def`, whose name shadows. Anything else, a block that isn't a literal
/// one among them, sets `opaque`: what it defines isn't read here.
fn block_shadows(
    b: &crate::expr::Expr,
    merge: Option<&[(crate::expr::Expr, crate::expr::Expr)]>,
    c: &mut MarkClass,
) {
    use crate::expr::{ExprNode, Literal};
    let ExprNode::Lambda { params, body, .. } = &*b.node else {
        c.opaque = true;
        return;
    };
    let key = |k: &crate::expr::Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    };
    let stmts = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect::<Vec<_>>(),
        _ => vec![body],
    };
    for st in stmts {
        if let Some(d) = st.nested_def() {
            c.shadows.insert(d.name.as_str().to_string());
            continue;
        }
        match &*st.node {
            ExprNode::Lit { value: Literal::Nil } => {}
            ExprNode::Send { recv, method, args, block, parenthesized }
                if recv.as_ref().is_none_or(|r| match &*r.node {
                    ExprNode::SelfRef => true,
                    ExprNode::Var { name, .. } => params.first() == Some(name),
                    _ => false,
                }) =>
            {
                let mut args = args.clone();
                if let Some(outer) = merge {
                    let own = args.iter().rposition(|a| matches!(&*a.node, ExprNode::Hash { .. }));
                    let inner: Vec<_> = match own.map(|i| &*args[i].node) {
                        Some(ExprNode::Hash { entries, .. }) => entries.clone(),
                        _ => Vec::new(),
                    };
                    if outer.iter().chain(&inner).any(|(k, _)| key(k).is_none()) {
                        c.opaque = true;
                        return;
                    }
                    let mut entries: Vec<_> = outer.iter().filter(|(k, _)| !inner.iter().any(|(ik, _)| key(ik) == key(k))).cloned().collect();
                    entries.extend(inner);
                    let hash = crate::expr::Expr::new(st.span, ExprNode::Hash { entries, kwargs: true });
                    match own {
                        Some(i) => args[i] = hash,
                        None => args.push(hash),
                    }
                }
                let call = ExprNode::Send { recv: None, method: method.clone(), args, block: block.clone(), parenthesized: *parenthesized };
                macro_shadows(&crate::expr::Expr::new(st.span, call), c);
            }
            _ => {
                c.opaque = true;
                return;
            }
        }
    }
}

/// The readers an association declares on its model: Rails defines them
/// in a module the model includes, so they come before its parent's
/// methods.
fn association_shadows(a: &crate::dialect::Association, shadows: &mut crate::det::HashSet<String>) {
    use crate::dialect::Association;
    let n = a.name().as_str();
    shadows.insert(n.to_string());
    match a {
        Association::HasMany { .. } | Association::HasAndBelongsToMany { .. } => {
            shadows.insert(format!("{}_ids", crate::naming::singularize(n)));
        }
        Association::BelongsTo { .. } | Association::HasOne { .. } => {
            for f in ["build_{}", "create_{}", "create_{}!", "reload_{}", "reset_{}", "{}_changed?", "{}_previously_changed?"] {
                shadows.insert(f.replace("{}", n));
            }
        }
    }
}

impl HtmlSafeMarks {
    pub(crate) fn of(app: &App) -> Self {
        let mut classes: crate::det::HashMap<String, MarkClass> = crate::det::HashMap::default();
        let singleton = |m: &crate::dialect::MethodDef| m.receiver == crate::dialect::MethodReceiver::Class;
        for m in &app.models {
            let c = classes.entry(m.name.0.as_str().to_string()).or_default();
            c.parent = m.parent.as_ref().map(|p| p.0.as_str().to_string());
            c.includes.extend(crate::analyze::model_includes(m).iter().map(|i| i.0.as_str().to_string()));
            c.defines.extend(m.methods().map(|d| (d.name.as_str().to_string(), singleton(d))));
            // A column's reader: the emitted model defines it on the class,
            // so it comes before an inherited `def` of the same name.
            c.shadows.extend(m.attributes.fields.keys().map(|k| k.as_str().to_string()));
            for item in &m.body {
                match item {
                    crate::dialect::ModelBodyItem::Unknown { expr, .. } => macro_shadows(expr, c),
                    crate::dialect::ModelBodyItem::Association { assoc, .. } => association_shadows(assoc, &mut c.shadows),
                    crate::dialect::ModelBodyItem::Alias { new, .. } => {
                        c.shadows.insert(new.as_str().to_string());
                    }
                    _ => {}
                }
            }
        }
        for lc in &app.library_classes {
            let c = classes.entry(lc.name.0.as_str().to_string()).or_default();
            if c.parent.is_none() {
                c.parent = lc.parent.as_ref().map(|p| p.0.as_str().to_string());
            }
            c.includes.extend(lc.includes().map(|i| i.0.as_str().to_string()));
            c.defines.extend(lc.methods().map(|d| (d.name.as_str().to_string(), singleton(d))));
            for e in lc.calls() {
                macro_shadows(e, c);
            }
        }
        // A concern's `included do` block defines its methods on each
        // class whose includes reach it, ahead of or after the class's own
        // `def` by source position: they shadow on the includer.
        let redefs: crate::det::HashMap<String, Vec<String>> = app
            .concern_included_redefs
            .iter()
            .map(|(m, names)| (m.0.as_str().to_string(), names.iter().map(|n| n.as_str().to_string()).collect()))
            .collect();
        if !redefs.is_empty() {
            let includers: Vec<String> = classes.keys().cloned().collect();
            for includer in includers {
                let mut queue = classes[&includer].includes.clone();
                let mut seen: crate::det::HashSet<String> = queue.iter().cloned().collect();
                let mut names = Vec::new();
                let mut i = 0;
                while i < queue.len() {
                    let m = queue[i].clone();
                    i += 1;
                    names.extend(redefs.get(&m).into_iter().flatten().cloned());
                    let nested = classes.get(&m).map(|k| k.includes.clone()).unwrap_or_default();
                    let spliced = app
                        .concern_model_items
                        .get(&ClassId(Symbol::from(m.as_str())))
                        .map(|items| crate::analyze::body_includes(items).into_iter().map(|c| c.0.as_str().to_string()).collect())
                        .unwrap_or_else(Vec::new);
                    for n in nested.into_iter().chain(spliced) {
                        if seen.insert(n.clone()) {
                            queue.push(n);
                        }
                    }
                }
                if let Some(c) = classes.get_mut(&includer) {
                    c.shadows.extend(names);
                }
            }
        }
        for (view, method) in &app.helper_views {
            let module = view_module_id(split_view_name(view.as_str()).0);
            classes.entry(module.0.as_str().to_string()).or_default().defines.insert((method.name.as_str().to_string(), true));
        }
        HtmlSafeMarks {
            classes,
            marked: app.html_safe_method_defs.iter().cloned().collect(),
            twins: app.html_safe_twins.iter().cloned().collect(),
            whole: app.html_safe_whole_defs.iter().cloned().collect(),
        }
    }

    /// Whether any definition of `method` is marked: the cheap test
    /// before a receiver is resolved.
    pub(super) fn names(&self, method: &str) -> bool {
        self.marked.iter().chain(&self.twins).any(|(_, m, _)| m == method)
    }

    /// Whether `method` on an instance of `class` (or, with `singleton`,
    /// on the constant `class`) resolves to a marked definition. The
    /// lookup takes Ruby's order, and the first class or module that
    /// defines the method decides: an instance call looks in the class,
    /// then its included modules, last included first, then its parent;
    /// a singleton call looks in the class, then the modules it extends,
    /// last extended first, then its parent. A method no known class
    /// defines isn't trusted, and neither is one that a class on the way
    /// gets from a call rather than a `def` (`attr_reader :label`), that
    /// a class answers through a prepended module, or that an included
    /// or extended module this app doesn't have could define. An
    /// extended module's own method isn't trusted either.
    pub(crate) fn resolves_marked(&self, class: &str, method: &str, singleton: bool) -> bool {
        self.resolves_in(&self.marked, class, method, singleton)
    }

    /// As `resolves_marked`, for a definition with a copy for the view.
    pub(super) fn resolves_to_twin(&self, class: &str, method: &str, singleton: bool, given: bool) -> bool {
        // A copy that only calls the method takes no arguments, and is made where a class under another answers for itself.
        if given && (self.definer(class, method, singleton).is_none() || !self.overriders(class, method, singleton).is_empty()) {
            return false;
        }
        // Its own copy, though what answers there is an `attr_reader` or a module's method.
        let own = self.twins.contains(&(class.to_string(), method.to_string(), singleton));
        own && !self.overridden_outside(&self.twins, class, class, method, singleton) || self.resolves_in(&self.twins, class, method, singleton)
    }

    /// Whether a bare `method` in `class` is Action View's helper: the class, or one it inherits from, includes a module of
    /// Rails' helpers, and no class or module of the app's on the way defines the name.
    pub(crate) fn reaches_view_helper(&self, class: &str, method: &str, singleton: bool) -> bool {
        let mut order = Vec::new();
        // Read on past it: which names that module has is not known here.
        let mut found = false;
        self.lookup_order(class, singleton, Via::Class, &mut order);
        // Nor where a class under it, or a module that one mixes in, has the name: the call reaches that one there.
        let named = |c: &String| self.classes.get(c).is_some_and(|k| k.shadows.contains(method) || k.defines.iter().any(|(m, _)| m == method));
        let under = |name: &String| {
            let mut order = Vec::new();
            self.lookup_order(name, singleton, Via::Class, &mut order);
            name != class && order.iter().any(|(c, _)| c == class) && order.iter().any(|(c, _)| named(c))
        };
        if self.classes.keys().any(under) {
            return false;
        }
        for (c, via) in &order {
            let Some(k) = self.classes.get(c) else {
                if *via == Via::Class {
                    continue;
                }
                if !c.starts_with("ActionView::Helpers") {
                    return false;
                }
                found = true;
                continue;
            };
            let side = singleton && *via == Via::Class;
            if k.opaque || k.shadows.contains(method) || k.defines.contains(&(method.to_string(), side)) {
                return false;
            }
        }
        found
    }

    /// Whether any class or module has `name`, by a `def` or by what a class-body call defines (`attr_accessor`).
    pub(crate) fn names_anywhere(&self, name: &str) -> bool {
        self.classes.values().any(|k| k.shadows.contains(name) || k.defines.iter().any(|(m, _)| m == name))
    }

    /// Whether `class` inherits from, or mixes in, `above`.
    fn is_under(&self, class: &str, above: &str, singleton: bool) -> bool {
        let mut order = Vec::new();
        self.lookup_order(class, singleton, Via::Class, &mut order);
        class != above && order.iter().any(|(c, _)| c == above)
    }

    /// The class or module whose `def` answers `method` on `class`; `None` where something else may.
    pub(crate) fn definer(&self, class: &str, method: &str, singleton: bool) -> Option<String> {
        self.definer_past(class, method, singleton, false)
    }

    /// `opaque`: read past a class that evaluates code into itself.
    fn definer_past(&self, class: &str, method: &str, singleton: bool, opaque: bool) -> Option<String> {
        let mut order = Vec::new();
        self.lookup_order(class, singleton, Via::Class, &mut order);
        for (c, via) in &order {
            let Some(k) = self.classes.get(c) else {
                if *via == Via::Class {
                    continue;
                }
                return None;
            };
            if k.opaque && !opaque || k.shadows.contains(method) || *via == Via::Extend && k.defines.contains(&(method.to_string(), false)) {
                return None;
            }
            if *via != Via::Extend && k.defines.contains(&(method.to_string(), singleton)) {
                return Some(c.clone());
            }
        }
        None
    }

    /// The classes under `class` that may answer `method` with another definition than its own, each with that one where it is known.
    pub(crate) fn overriders(&self, class: &str, method: &str, singleton: bool) -> Vec<(String, Option<String>)> {
        let mut under: Vec<&String> = self.classes.keys().filter(|name| self.is_under(name, class, singleton)).collect();
        under.sort_unstable();
        under.into_iter()
            // Not one for code it evaluates alone, as nothing says it is about this name.
            .map(|name| (name.clone(), self.definer_past(name, method, singleton, true)))
            .filter(|(_, d)| d.as_deref() != Some(class)).collect()
    }

    /// Whether `method` on an object of `class` is that class's own `def` and no other: not the name's other side, nor a class's under it.
    pub(crate) fn answers_alone(&self, class: &str, method: &str, singleton: bool) -> bool {
        self.definer(class, method, singleton).as_deref() == Some(class)
            && self.classes.get(class).is_some_and(|k| !k.defines.contains(&(method.to_string(), !singleton)))
            && self.overriders(class, method, singleton).is_empty()
    }

    /// Whether what an object typed `class` answers is not known, a class under it answering `method` out of `set`.
    fn overridden_outside(&self, set: &crate::det::HashSet<(String, String, bool)>, own: &str, class: &str, method: &str, singleton: bool) -> bool {
        self.overriders(class, method, singleton)
            .into_iter()
            .filter(|(_, definer)| definer.as_deref() != Some(own))
            .any(|(name, definer)| {
                // The class's own entry too: a copy stands on it where a module's method answers.
                [Some(name), definer].into_iter().flatten().all(|c| !set.contains(&(c, method.to_string(), singleton)))
            })
    }

    pub(super) fn resolves_whole(&self, class: &str, method: &str, singleton: bool) -> bool {
        self.resolves_in(&self.whole, class, method, singleton)
    }

    fn resolves_in(&self, set: &crate::det::HashSet<(String, String, bool)>, class: &str, method: &str, singleton: bool) -> bool {
        let mut order = Vec::new();
        self.lookup_order(class, singleton, Via::Class, &mut order);
        for (c, via) in &order {
            let Some(k) = self.classes.get(c) else {
                if *via == Via::Class {
                    // A parent this app doesn't have (`ActiveRecord::Base`)
                    // ends the chain.
                    continue;
                }
                return false;
            };
            if k.opaque || k.shadows.contains(method) {
                return false;
            }
            if *via == Via::Extend {
                if k.defines.contains(&(method.to_string(), false)) {
                    return false;
                }
                continue;
            }
            if k.defines.contains(&(method.to_string(), singleton)) {
                return set.contains(&(c.clone(), method.to_string(), singleton)) && !self.overridden_outside(set, c, class, method, singleton);
            }
        }
        false
    }

    fn lookup_order(&self, class: &str, singleton: bool, via: Via, out: &mut Vec<(String, Via)>) {
        if out.iter().any(|(c, v)| c == class && *v == via) {
            return;
        }
        out.push((class.to_string(), via));
        let Some(k) = self.classes.get(class) else { return };
        if via == Via::Extend || !singleton {
            for inc in k.includes.iter().rev() {
                self.lookup_order(inc, false, if via == Via::Extend { Via::Extend } else { Via::Include }, out);
            }
        }
        if via != Via::Class {
            return;
        }
        if singleton {
            for ext in k.extends.iter().rev() {
                self.lookup_order(ext, false, Via::Extend, out);
            }
        }
        if let Some(p) = &k.parent {
            self.lookup_order(p, singleton, Via::Class, out);
        }
    }
}

/// How the lookup reached a class or module: as the receiver's class or
/// one of its parents, as an included module, or as an extended one
/// (whose instance methods answer singleton calls).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Via {
    Class,
    Include,
    Extend,
}

/// Every `belongs_to`/`has_one` association name across the app's models
/// — the single-record readers whose result is a record or nil (see
/// `ViewCtx::reference_reads`). has_many names stay out: collections keep
/// the `empty?`-based predicate forms.
/// Non-bool `typed_store` attribute names with no default across the
/// app's models — readers that yield nil when the attribute is unset.
/// Bool attributes stay out (their read sites are truthiness tests,
/// and the synthesized `<name>?` predicate handles the Rails form).
fn nilable_scalar_reader_names(app: &App) -> crate::det::HashSet<String> {
    let mut out = crate::det::HashSet::default();
    for m in &app.models {
        for (_col, attrs) in crate::lower::typed_store::typed_store_decls(&m.body) {
            for a in attrs {
                if !a.is_bool && a.nilable() {
                    out.insert(a.name.as_str().to_string());
                }
            }
        }
    }
    out
}

/// True when any class, `Data.define` block, or model defines an instance
/// `any?` without also defining `empty?`. In that case `predicates.rs`
/// preserves `x.any?` on untyped/class receivers instead of rewriting to
/// `!x.empty?`.
fn app_has_custom_any(app: &App) -> bool {
    app_has_custom_collection_pred(app, "any?")
}

/// True when any class, `Data.define` block, or model defines an instance
/// `none?` without also defining `empty?`. In that case `predicates.rs`
/// preserves `x.none?` on untyped/class receivers instead of rewriting to
/// `x.empty?`.
fn app_has_custom_none(app: &App) -> bool {
    app_has_custom_collection_pred(app, "none?")
}

fn app_has_custom_collection_pred(app: &App, pred: &str) -> bool {
    let custom_pred = |methods: &[&MethodDef]| {
        let has_pred = methods.iter().any(|m| {
            matches!(m.receiver, MethodReceiver::Instance) && m.name.as_str() == pred
        });
        let has_empty = methods.iter().any(|m| {
            matches!(m.receiver, MethodReceiver::Instance) && m.name.as_str() == "empty?"
        });
        has_pred && !has_empty
    };
    app.library_classes.iter().any(|lc| {
        let refs: Vec<&MethodDef> = lc.methods().collect();
        custom_pred(&refs)
    }) || app.models.iter().any(|m| {
        let refs: Vec<&MethodDef> = m
            .body
            .iter()
            .filter_map(|item| match item {
                crate::dialect::ModelBodyItem::Method { method, .. } => Some(method),
                _ => None,
            })
            .collect();
        custom_pred(&refs)
    })
}

/// Does a class of the app define `blank?`, `present?` or `presence`, for its instances or itself? Then only the receiver
/// can answer the call, unless it is known to be a String (`predicates::ground_blank_calls`).
fn app_has_own_blank(app: &App) -> bool {
    let own = |m: &MethodDef| matches!(m.name.as_str(), "blank?" | "present?" | "presence");
    app.library_classes.iter().any(|lc| lc.methods().any(own))
        || app.models.iter().any(|m| {
            m.body.iter().any(|item| matches!(item, crate::dialect::ModelBodyItem::Method { method, .. } if own(method)))
        })
}

/// Per-model bool-reader names (full class identity → reader set):
/// Boolean schema columns plus bool `typed_store` attrs. `f.check_box`
/// grounds its checked state through these — a bool reader reduces the
/// runtime `checked_box_attr` seam to a plain ternary on the typed
/// reader.
fn bool_reader_names(
    app: &App,
) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    let mut out = crate::det::HashMap::default();
    for m in &app.models {
        let mut set = crate::det::HashSet::default();
        if let Some(table) = app.schema.tables.get(&m.table.0) {
            for col in &table.columns {
                if matches!(col.col_type, crate::schema::ColumnType::Boolean) {
                    set.insert(col.name.as_str().to_string());
                }
            }
        }
        for (_store, attrs) in crate::lower::typed_store::typed_store_decls(&m.body) {
            for a in attrs {
                if a.is_bool {
                    set.insert(a.name.as_str().to_string());
                }
            }
        }
        for (name, ty) in crate::lower::model_to_library::attribute_api_decls(&m.body) {
            if ty.as_ref().is_some_and(|ty| ty.as_str() == "boolean") {
                set.insert(name.as_str().to_string());
            }
        }
        out.insert(m.name.0.as_str().to_owned(), set);
    }
    inherit_model_readers(app, &mut out);
    out
}

/// Per-model string columns whose `""` is the value Rails holds too: a nullable one, or one with a default. A NOT
/// NULL column with no default holds `""` here where a new record holds nil in Rails, so its `""` stays unsure.
fn kept_empty_column_names(
    app: &App,
) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    let mut out = crate::det::HashMap::default();
    for m in &app.models {
        let mut set = crate::det::HashSet::default();
        if let Some(table) = app.schema.tables.get(&m.table.0) {
            for col in &table.columns {
                if matches!(col.col_type, crate::schema::ColumnType::String { .. } | crate::schema::ColumnType::Text)
                    && (col.nullable || col.default.is_some())
                {
                    set.insert(col.name.as_str().to_string());
                }
            }
        }
        for method in m.methods().filter(|method| method.receiver == crate::dialect::MethodReceiver::Instance) {
            set.remove(method.name.as_str());
        }
        out.insert(m.name.0.as_str().to_owned(), set);
    }
    inherit_model_readers(app, &mut out);
    out
}

/// Per-model schema columns that hold one value (not `json`/`jsonb`, which may hold a list; an `hstore`'s Hash is no
/// list of options, in Rails its pairs), keyed like `bool_reader_names`.
fn column_names(app: &App) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    let mut out: crate::det::HashMap<_, _> = app
        .models
        .iter()
        .map(|m| {
            let columns = app.schema.tables.get(&m.table.0).into_iter().flat_map(|table| &table.columns);
            (m.name.0.as_str().to_owned(), columns.map(|col| col.name.as_str().to_owned()).collect())
        })
        .collect();
    inherit_model_readers(app, &mut out);
    out
}

fn scalar_column_names(
    app: &App,
) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    let mut out = crate::det::HashMap::default();
    for m in &app.models {
        let mut set = crate::det::HashSet::default();
        if let Some(table) = app.schema.tables.get(&m.table.0) {
            for col in &table.columns {
                if !matches!(col.col_type, crate::schema::ColumnType::Json | crate::schema::ColumnType::Jsonb) {
                    set.insert(col.name.as_str().to_string());
                }
            }
        }
        // A serialized column, or one the model reads through a method of its own, may answer a list.
        for decl in crate::lower::serialize::serialize_decls(m) {
            set.remove(decl.column.as_str());
        }
        for decl in crate::lower::serialize::coded_serialize_decls(m) {
            set.remove(decl.column.as_str());
        }
        for method in m.methods() {
            set.remove(method.name.as_str());
        }
        out.insert(m.name.0.as_str().to_owned(), set);
    }
    inherit_model_readers(app, &mut out);
    out
}

/// Per-model integer columns and attributes, keyed like `bool_reader_names`.
fn int_reader_names(
    app: &App,
) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    let mut out = crate::det::HashMap::default();
    for m in &app.models {
        let mut set = crate::det::HashSet::default();
        if let Some(table) = app.schema.tables.get(&m.table.0) {
            for col in &table.columns {
                if matches!(col.col_type, crate::schema::ColumnType::Integer | crate::schema::ColumnType::BigInt) {
                    set.insert(col.name.as_str().to_string());
                }
            }
        }
        for (_store, attrs) in crate::lower::typed_store::typed_store_decls(&m.body) {
            for a in attrs {
                if !a.is_array && matches!(a.decl_ty.as_str(), "integer" | "big_integer") {
                    set.insert(a.name.as_str().to_string());
                }
            }
        }
        for (name, ty) in crate::lower::model_to_library::attribute_api_decls(&m.body) {
            if ty.as_ref().is_some_and(|ty| matches!(ty.as_str(), "integer" | "big_integer")) {
                set.insert(name.as_str().to_string());
            }
        }
        out.insert(m.name.0.as_str().to_owned(), set);
    }
    inherit_model_readers(app, &mut out);
    out
}

/// Per-model datetime/timestamp and date columns, keyed like
/// `bool_reader_names`.
fn time_column_names(
    app: &App,
) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    let mut out = crate::det::HashMap::default();
    for m in &app.models {
        let mut set = crate::det::HashSet::default();
        if let Some(table) = app.schema.tables.get(&m.table.0) {
            for col in &table.columns {
                if matches!(col.col_type, crate::schema::ColumnType::DateTime | crate::schema::ColumnType::Date | crate::schema::ColumnType::Time | crate::schema::ColumnType::Clock) {
                    set.insert(col.name.as_str().to_string());
                }
            }
        }
        out.insert(m.name.0.as_str().to_owned(), set);
    }
    out
}

/// Per-model NON-COLUMN attribute readers: `typed_store` attributes
/// (lobsters' `User` keeps `homepage`, `github_username` and a dozen
/// more inside its serialized `settings` column) plus `attribute`-DSL
/// names. A form field reads its value through the record's `[]`
/// indexer, which only knows schema columns — one of these reads back
/// nil there, so the field renders with no `value=` and the settings
/// page showed every stored preference as blank. These go through the
/// synthesized READER instead.
fn store_reader_names(
    app: &App,
) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    let mut out = crate::det::HashMap::default();
    for m in &app.models {
        let mut set = crate::det::HashSet::default();
        for (_store, attrs) in crate::lower::typed_store::typed_store_decls(&m.body) {
            for a in attrs {
                set.insert(a.name.as_str().to_string());
            }
        }
        for (name, _ty) in crate::lower::model_to_library::attribute_api_decls(&m.body) {
            set.insert(name.as_str().to_string());
        }
        // Rails' field reads `public_send(field)`: a public hand-written reader callable with no argument, or a delegated one, answers too.
        // Not each `attr_reader` alike: one under a bare `private` is a private reader, which `public_send` does not reach.
        let mut public_section = true;
        for item in &m.body {
            // A later `def` replaces an earlier accessor of the name: one that is private, or takes an argument, reads nothing.
            if let crate::dialect::ModelBodyItem::Method { method, .. } = item
                && method.receiver == crate::dialect::MethodReceiver::Instance
            {
                set.remove(method.name.as_str());
            }
            match item {
                crate::dialect::ModelBodyItem::Method { method, .. }
                    if method.receiver == crate::dialect::MethodReceiver::Instance
                        && method.unsupported_formals.is_none()
                        && method.params.iter().all(|p| (p.default.is_some() || p.rest) && !p.forwarding)
                        && method.visibility == crate::dialect::MethodVisibility::Public =>
                {
                    set.insert(method.name.as_str().to_string());
                }
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
                    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node {
                        match method.as_str() {
                            "private" | "protected" if args.is_empty() => public_section = false,
                            "public" if args.is_empty() => public_section = true,
                            "attr_reader" | "attr_accessor" if public_section => {
                                set.extend(args.iter().filter_map(|a| match &*a.node {
                                    ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
                                    _ => None,
                                }));
                            }
                            _ => {}
                        }
                    }
                    set.extend(delegated_reader_names(expr));
                }
                _ => {}
            }
        }
        // A real column of the same name wins — the indexer knows it,
        // and the indexer is what applies the column's cast.
        if let Some(table) = app.schema.tables.get(&m.table.0) {
            for col in &table.columns {
                set.remove(col.name.as_str());
            }
        }
        out.insert(m.name.0.as_str().to_owned(), set);
    }
    // Non-ActiveRecord form objects (`app.library_classes`, e.g. `ActiveModel::Model`
    // form classes) have no AR `[]` column indexer; their fields are read through
    // their public 0-arg instance methods (including synthesized `attr_reader`s).
    let model_names: crate::det::HashSet<&str> =
        app.models.iter().map(|m| m.name.0.as_str()).collect();
    for lc in &app.library_classes {
        if lc.is_module || model_names.contains(lc.name.0.as_str()) {
            continue;
        }
        let set = out.entry(lc.name.0.as_str().to_owned()).or_default();
        for method in lc.methods() {
            if method.receiver == crate::dialect::MethodReceiver::Instance
                && method.unsupported_formals.is_none()
                && method.params.iter().all(|p| (p.default.is_some() || p.rest) && !p.forwarding)
                && method.visibility == crate::dialect::MethodVisibility::Public
            {
                set.insert(method.name.as_str().to_string());
            }
        }
    }
    inherit_model_readers(app, &mut out);
    out
}

/// `delegate :a, :b, to: :x` → `a`, `b`. A `prefix:` renames them, so it names none here.
fn delegated_reader_names(expr: &Expr) -> Vec<String> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return Vec::new() };
    if method.as_str() != "delegate" {
        return Vec::new();
    }
    let Some(ExprNode::Hash { entries, .. }) = args.last().map(|a| &*a.node) else { return Vec::new() };
    let has = |key: &str| entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key));
    if !has("to") || has("prefix") || has("private") {
        return Vec::new();
    }
    args.iter()
        .filter_map(|a| match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
            _ => None,
        })
        .collect()
}

fn inherit_model_readers(app: &App, readers: &mut crate::det::HashMap<String, crate::det::HashSet<String>>) {
    let parents: crate::det::HashMap<_, _> = app.library_classes.iter()
        .filter_map(|class| class.parent.as_ref().map(|parent| (&class.name, parent))).collect();
    for class in app.library_classes.iter().filter(|class| !class.is_module) {
        if readers.contains_key(class.name.0.as_str()) { continue; }
        let mut parent = class.parent.as_ref();
        let mut seen = crate::det::HashSet::default();
        while let Some(id) = parent {
            if !seen.insert(id) { break; }
            if let Some(inherited) = readers.get(id.0.as_str()).cloned() {
                readers.insert(class.name.0.as_str().to_owned(), inherited);
                break;
            }
            parent = parents.get(id).copied();
        }
    }
}

fn reference_reader_names(app: &App) -> crate::det::HashSet<String> {
    use crate::dialect::Association;
    let mut out = crate::det::HashSet::default();
    for m in &app.models {
        for a in m.associations() {
            match a {
                Association::BelongsTo { name, .. } | Association::HasOne { name, .. } => {
                    out.insert(name.as_str().to_string());
                }
                _ => {}
            }
        }
    }
    // Partial locals holding an ActiveRecord model instance (e.g. `evaluator`,
    // `judge` in a form partial) do not respond to `empty?`; treat a model's
    // singular param/leaf name as a record reference whenever it does not
    // collide with any schema column name.
    let schema_cols: crate::det::HashSet<&str> = app
        .schema
        .tables
        .values()
        .flat_map(|t| t.columns.iter().map(|c| c.name.as_str()))
        .collect();
    for m in &app.models {
        let param_key = app.model_param_key(m.name.0.as_str());
        if !schema_cols.contains(param_key.as_str()) {
            out.insert(param_key);
        }
        if let Some((_, leaf)) = m.name.0.as_str().rsplit_once("::") {
            let leaf_snake = snake_case(leaf);
            if !schema_cols.contains(leaf_snake.as_str()) {
                out.insert(leaf_snake);
            }
        }
    }
    out
}

/// Full target identity for a nested form; the field name alone is not
/// evidence of its record class. Polymorphic and external targets stay unknown.
fn nested_record_classes(app: &App) -> crate::det::HashMap<(String, String), String> {
    use crate::dialect::{Association, Model};
    use crate::ident::ClassId;
    // A unique declaration supplies its own associations and written parent.
    // Reopenings have no whole-class merge contract, so stay unresolved here.
    let mut definitions: crate::det::HashMap<
        &ClassId, Option<(Option<&ClassId>, Option<&Model>)>,
    > = crate::det::HashMap::default();
    for model in &app.models {
        match definitions.entry(&model.name) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(Some((model.parent.as_ref(), Some(model))));
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => { entry.insert(None); }
        }
    }
    for class in app.library_classes.iter().filter(|class| !class.is_module) {
        match definitions.entry(&class.name) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(Some((class.parent.as_ref(), None)));
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => { entry.insert(None); }
        }
    }
    let mut out = crate::det::HashMap::default();
    for owner in definitions.keys() {
        let mut current = Some(*owner);
        let mut visited = crate::det::HashSet::default();
        let mut readers = crate::det::HashSet::default();
        while let Some(id) = current {
            if !visited.insert(id) { break; }
            let Some(Some((parent, model))) = definitions.get(id) else { break };
            if let Some(model) = model {
                for association in model.associations().collect::<Vec<_>>().into_iter().rev() {
                    // An unknown or differently shaped local association also
                    // shadows its parent's declaration of the same reader.
                    if !readers.insert(association.name()) { continue; }
                    let target = match association {
                        Association::HasOne { target, .. }
                        | Association::HasMany { target, .. }
                        | Association::BelongsTo { target, polymorphic: false, .. }
                            if definitions.contains_key(target) => Some(target),
                        _ => None,
                    };
                    if let Some(target) = target {
                        out.insert((owner.0.as_str().to_owned(), association.name().as_str().to_owned()), target.0.as_str().to_owned());
                    }
                }
            }
            current = *parent;
        }
    }
    out
}

/// Single-record association reader name → target-model snake singular
/// (`invited_by_user` → `user`), across the app's models. Consumed by
/// `emit_url_arg`: a `link_to text, story.user`-style URL argument
/// resolves polymorphically to `RouteHelpers.user_path(story.user)` —
/// the record rides whole so the route helper's `to_param` picks up a
/// custom implementation (lobsters' User#to_param is `username`).
/// A name two models point at DIFFERENT targets is dropped as
/// ambiguous rather than guessed.
fn reference_target_names(app: &App) -> crate::det::HashMap<String, String> {
    use crate::dialect::Association;
    let mut out = crate::det::HashMap::default();
    let mut ambiguous = crate::det::HashSet::default();
    for m in &app.models {
        for a in m.associations() {
            let (name, target) = match a {
                Association::BelongsTo { name, target, .. }
                | Association::HasOne { name, target, .. } => (name, target),
                _ => continue,
            };
            let key = name.as_str().to_string();
            let val = app.model_param_key(target.0.as_str());
            match out.get(&key) {
                Some(existing) if existing != &val => {
                    ambiguous.insert(key);
                }
                _ => {
                    out.insert(key, val);
                }
            }
        }
    }
    for k in ambiguous {
        out.remove(&k);
    }
    out
}

impl ViewCtx {
    /// The local this view's `@ivar` reads as (see `ivar_local_names`).
    pub(super) fn ivar_local(&self, ivar: &str) -> String {
        ivar_local(&self.ivar_locals, ivar)
    }

    /// The ivar `local` reads, when it is spelled apart from it
    /// (`author_` for `@author`, see `view_ivar_locals`).
    pub(super) fn renamed_ivar(&self, local: &str) -> Option<&str> {
        self.ivar_locals.iter().find(|(ivar, l)| l.as_str() == local && ivar.as_str() != local).map(|(ivar, _)| ivar.as_str())
    }

    /// Whether the local `local` is what `@<ivar>` was threaded in as.
    pub(super) fn reads_ivar(&self, local: &str, ivar: &str) -> bool {
        match self.renamed_ivar(local) {
            Some(read) => read == ivar,
            None => local == ivar && self.ivar_params.iter().any(|x| x == local) && !self.assigned_locals.iter().any(|x| x == local),
        }
    }

    pub(super) fn is_local(&self, n: &str) -> bool {
        self.locals.iter().any(|x| x == n)
    }
    /// True when `n` is a local Rails binds here (a declared or handed
    /// partial local, the record, a block param), not a closure ivar
    /// that only took the name.
    pub(super) fn binds_local(&self, n: &str) -> bool {
        self.is_local(n) && !self.ivar_params.iter().any(|x| x == n)
    }
    /// True when `e` reads such a local: a bare name with no arguments
    /// or parentheses. `name(...)` and `name()` call the method even
    /// where a local has the name, as in Ruby.
    pub(super) fn reads_local(&self, e: &Expr) -> bool {
        matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, parenthesized: false }
            if args.is_empty() && self.binds_local(method.as_str()))
    }
    /// True when `@<n>` is assigned a partial-options value in some
    /// controller action (a bare partial-name string or a `{partial: …}`
    /// hash), so a bare `render @<n>` should dispatch over the pool
    /// instead of rendering `@<n>` as a record collection.
    pub(super) fn is_options_ivar(&self, n: &str) -> bool {
        self.dyn_pools
            .contains_key(&(self.resource_dir.clone(), Symbol::from(n)))
    }
    pub(super) fn with_locals(&self, more: impl IntoIterator<Item = String>) -> Self {
        let mut next = self.inlined();
        for n in more {
            next.shadow_flash(&n);
            next.ivar_params.retain(|x| x != &n);
            next.held_ivars.retain(|held| held != &n);
            next.non_model_locals.retain(|x| x != &n);
            if next.str_ivars.contains(&n) {
                std::rc::Rc::make_mut(&mut next.str_ivars).remove(&n);
            }
            if !next.locals.iter().any(|x| x == &n) {
                next.locals.push(n);
            }
        }
        next
    }

    /// This scope for a block body inlined into the view, where a `next` or `break` would leave an enclosing block.
    pub(super) fn inlined(&self) -> Self {
        ViewCtx { in_kept_block: false, ..self.clone() }
    }

    /// This scope from `stmt` on, when it assigns a local named as one of
    /// the flash params (`<% notice = "Local" %>`, at any depth): the
    /// param holds that local from there, as a block param does.
    pub(super) fn after_assigning(&self, stmt: &Expr) -> Option<Self> {
        let hit: Vec<String> =
            self.own_flash.iter().flatten().filter(|f| assigns_local(stmt, f)).cloned().collect();
        (!hit.is_empty()).then(|| {
            let mut next = self.clone();
            for n in &hit {
                next.shadow_flash(n);
            }
            next
        })
    }

    /// A local named as a flash param shadows it, so a partial rendered
    /// in its scope gets nil for that slot (`locals_extra_args`), never
    /// the local: Rails reads the request's flash there, which only the
    /// param held.
    fn shadow_flash(&mut self, name: &str) {
        for slot in &mut self.own_flash {
            if slot.as_deref() == Some(name) {
                *slot = None;
            }
        }
    }

    /// This scope with renders looking partials up in exactly `formats`.
    pub(super) fn in_formats(&self, formats: &[&str]) -> Self {
        Self { formats: formats.iter().map(|f| f.to_string()).collect(), ..self.clone() }
    }

    /// This scope for a `render` called with `args`: its `formats:`
    /// option replaces the lookup for that render and all it renders, a
    /// layout's block included (`ActionView::Base#in_rendering_context`).
    pub(super) fn for_render(&self, args: &[Expr]) -> Self {
        match crate::lower::view::render_formats_option(args) {
            Some(formats) => self.in_formats(&formats),
            None => self.clone(),
        }
    }

    /// The format of the `(module, stem)` variant of `kind` a render here
    /// reaches: the first of `formats` the view has one in. The html one
    /// is the fallback a Turbo request leaves in Rails' lookup — its
    /// `Accept` lists `text/html`, and the `turbo_stream` builder adds
    /// `:html`. With none, html too: the name every call site had before
    /// formats were told apart, for a view `view_formats` does not index.
    pub(super) fn render_format(&self, kind: ViewKind, module: &str, stem: &str) -> &str {
        let key = (module.to_string(), stem.to_string());
        self.formats
            .iter()
            .find(|f| self.view_formats.contains(&(key.clone(), kind, (*f).clone())))
            .map_or("html", String::as_str)
    }

    /// The method a render of the `(module, stem)` view of `kind` calls,
    /// named as `build_library_class` names the variant `render_format`
    /// picks.
    pub(super) fn render_method(&self, kind: ViewKind, module: &str, stem: &str) -> Symbol {
        crate::lower::view::view_method_name_for(stem, self.render_format(kind, module, stem))
    }
}

/// Whether `e` assigns the local `name` anywhere in it: `=`, `||=` and
/// the other compound forms, or a multiple assignment.
fn assigns_local(e: &Expr, name: &str) -> bool {
    let is_it = |t: &LValue| matches!(t, LValue::Var { name: n, .. } if n.as_str() == name);
    let mut found = match &*e.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => is_it(target),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(is_it),
        _ => false,
    };
    e.node.for_each_child(&mut |c| found = found || assigns_local(c, name));
    found
}

// ── small IR constructors ────────────────────────────────────────

/// `<accumulator> = String.new` — synthesized once per template body.
/// The accumulator name comes from the active ViewCtx (`io` at top
/// level; `body` inside `form_with` blocks).
///
/// Tagged with `IrHint::StringBuilderInit` so non-Ruby emitters that
/// have a more idiomatic accumulator form (Crystal `String::Builder`,
/// Go `strings.Builder`, TS array+join) can pick it up. Ruby/Spinel/
/// Rust ignore the hint (their canonical form already matches).
pub(super) fn assign_accumulator_string_new(name: &str) -> Expr {
    let string_const = Expr::new(
        Span::synthetic(),
        ExprNode::Const { path: vec![Symbol::from("String")] },
    );
    let new_call = send(Some(string_const), "new", Vec::new(), None, false);
    let mut e = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: Symbol::from(name) },
            value: new_call,
        },
    );
    e.set_hint(Some(IrHint::StringBuilderInit));
    e
}

/// `<accumulator> << <arg>` — the per-step append. Always emits with
/// `<<` (a binary operator the Ruby emit_send_base rewrites to infix
/// form), so the source comes out as `io << arg`, not `io.<<(arg)`.
///
/// Tagged with `IrHint::StringBuilderAppend` so emitters can pick the
/// target-idiomatic append form (Go `WriteString`, TS array `push`).
pub(super) fn accumulator_append_call(arg: Expr, ctx: &ViewCtx) -> Expr {
    let mut e = send(
        Some(var_ref(Symbol::from(ctx.accumulator.as_str()))),
        "<<",
        vec![arg],
        None,
        false,
    );
    e.set_hint(Some(IrHint::StringBuilderAppend));
    e
}

/// Terminal `<accumulator>` reference at the tail of a view function
/// body — returns the accumulated string. Distinct from `var_ref` so
/// only this site picks up `IrHint::StringBuilderResult`; generic Var
/// references to `io` elsewhere stay untagged.
pub(super) fn accumulator_result_ref(name: &str) -> Expr {
    let mut e = var_ref(Symbol::from(name));
    e.set_hint(Some(IrHint::StringBuilderResult));
    e
}

pub(crate) fn view_helpers_call(method: &str, args: Vec<Expr>) -> Expr {
    // Constant-fold `html_escape("literal")`. The escape is deterministic
    // and the literal never changes, so escaping static class strings and
    // button labels on every request is pure waste — the spinel profile
    // showed the regex escaper (`re_exec`) running per request, mostly on
    // compile-time constants. Emit the pre-escaped literal instead. This is
    // byte-identical to the runtime call it replaces: the same 5-char set
    // as `ViewHelpers::HTML_ESCAPES` (`& < > " '`), which is also Rails',
    // so `compare` is unaffected. Only bare String literals fold; dynamic
    // args (article.title, …) keep the runtime call.
    if method == "html_escape" && args.len() == 1 {
        if let ExprNode::Lit { value: Literal::Str { value } } = &*args[0].node {
            return lit_str(html_escape_fold(value));
        }
    }
    let recv = Expr::new(
        Span::synthetic(),
        ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")] },
    );
    // Trailing-kwargs vs explicit-Hash decision happens in the body
    // typer's `normalize_trailing_kwargs` — it consults the receiver
    // class's resolved method signature and flips `kwargs: true →
    // false` only for callees declared with positional Hash params
    // (link_to / button_to / stylesheet_link_tag etc. take `opts =
    // {}`). Keyword-param helpers (truncate, etc.) keep `kwargs:
    // true` so they bind to the right named slot.
    send(Some(recv), method, args, None, true)
}

/// `ActionView::ViewHelpers.url_for_path(RouteHelpers.<stem>_path(args))`
/// — the grounding for bare `<x>_url` helpers in ERB views.
/// `url_for_path` is the shared URL seam used by jbuilder too: Ruby-family
/// views take the request's host (not an app's `Rails.application.domain`) and normalize the
/// scheme's standard port, while strict targets keep the path because
/// their views have no request context. Shared by ERB helper rewriting,
/// the form-action resolver, and the URL-position classifier.
pub(crate) fn absolute_url_interp(stem: &str, args: Vec<Expr>) -> Expr {
    let path_call = route_helpers_call(&format!("{stem}_path"), args);
    view_helpers_call("url_for_path", vec![path_call])
}

/// `Rails.application.<method>` — the framework-default readers
/// (`protocol`, `domain`) every absolute URL is grounded against.
pub(crate) fn rails_application_call(method: &str) -> Expr {
    let rails_app = send(
        Some(Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("Rails")] },
        )),
        "application",
        Vec::new(),
        None,
        false,
    );
    send(Some(rails_app), method, Vec::new(), None, false)
}

pub(super) fn route_helpers_call(method: &str, args: Vec<Expr>) -> Expr {
    let recv = Expr::new(
        Span::synthetic(),
        ExprNode::Const { path: vec![Symbol::from("RouteHelpers")] },
    );
    send(Some(recv), method, args, None, true)
}

/// A MEMBER route helper call: `RouteHelpers.<name>_path(<member>)`,
/// with the member argument dropped when the generated helper takes no
/// required positional.
///
/// One home for the five places that build a record-in-URL call (the
/// three `form_with` action arms, the bare-record URL arg, and the
/// association-reader arm). Each of them had the id/`to_param`/whole-
/// record choice already right and the ARITY question not asked at all,
/// which is a singular Rails resource's whole failure mode — see
/// `ViewCtx::route_helper_arity`.
///
/// A helper the map does not know keeps the argument: an unknown name is
/// either a harness with no route table or a helper this pass is not the
/// oracle for, and dropping an argument there would silently change a
/// working URL.
pub(super) fn member_path_call(ctx: &ViewCtx, name: &str, member: Expr) -> Expr {
    let takes_member = ctx.route_helper_arity.get(name).is_none_or(|n| *n > 0);
    route_helpers_call(name, if takes_member { vec![member] } else { Vec::new() })
}

/// A `Send` constructor that makes the parenthesized flag explicit on
/// the call site. The Ruby emitter ignores the flag for zero-arg calls
/// (always emits `recv.method`), so it's safe to pass `true` for any
/// helper Send regardless of arity.
pub(super) fn send(
    recv: Option<Expr>,
    method: &str,
    args: Vec<Expr>,
    block: Option<Expr>,
    parenthesized: bool,
) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv,
            method: Symbol::from(method),
            args,
            block,
            parenthesized,
        },
    )
}

/// The bare name an expression reads as, if any — a local, an ivar, or
/// a receiver-less zero-arg send (which is how an ERB-ingested body
/// spells a template local, and how a helper's own reader parses;
/// prism cannot prove the difference). The shape behind every
/// name-based signal in this pipeline.
pub(crate) fn bare_record_name(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Var { name, .. } => Some(name.as_str().to_string()),
        ExprNode::Ivar { name } => Some(name.as_str().to_string()),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(method.as_str().to_string())
        }
        _ => None,
    }
}

pub(crate) fn lit_str(s: String) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Lit { value: Literal::Str { value: s } },
    )
}

/// Apply `ViewHelpers::HTML_ESCAPES` at compile time. Single pass over the
/// input so an introduced `&` is never re-escaped — matching the runtime
/// `s.gsub(/[&<>"']/, HTML_ESCAPES)` byte-for-byte (and Rails').
pub(super) fn html_escape_fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn lit_sym(s: Symbol) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Lit { value: Literal::Sym { value: s } },
    )
}

pub(super) fn nil_lit() -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
}

pub(super) fn var_ref(name: Symbol) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name })
}

pub(super) fn seq(exprs: Vec<Expr>) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Seq { exprs })
}

/// Placeholder for unrecognized template shapes — keeps the lowered
/// output well-formed Ruby (a no-op string append) so the file parses.
/// The tag is purely advisory; callers can grep for it to find gaps.
/// The accumulator-aware path uses `walk_stmt`'s ctx, but this helper
/// has none in scope, so it falls back to the default `io` accumulator.
/// Acceptable since today's gaps either land at the top level or
/// inside scopes that still have an `io` shadow at runtime.
/// The view walker's catch-all: a template statement it cannot lower
/// becomes an empty append, so the emitted view still parses.
///
/// It also FILES the drop. The `tag` used to be discarded (`let _ =
/// tag`), which made this the one place in the pipeline where modeling
/// debt left no ledger line: campfire's `<% turbo_page_requires_reload
/// %>` — a turbo-rails helper that adds a `<meta name="turbo-visit-
/// control">` to the page head — vanished from `sessions/new` with the
/// emit reporting nothing at all. A page that silently loses a tag is
/// worse than one that fails, because nothing points at it.
///
/// Warning, not Error: the surrounding template still renders, and
/// every one of these has rendered for as long as the walker has had a
/// catch-all. The invariant this restores is that the count is
/// VISIBLE.
pub(super) fn todo_io_append(tag: &str, span: crate::span::Span) -> Expr {
    crate::emit::diagnostics::push(crate::lower::residue_diagnostic(
        "view_walker",
        tag,
        span,
        "statement shape not lowered",
        format!(
            "template statement dropped ({tag}) — it contributes no output and \
             runs no side effect in the emitted view"
        ),
    ));
    noop_io_append()
}

/// `io << ""` — a statement that keeps an arm non-empty while rendering
/// nothing. The catch-all's body without its ledger line, for statements
/// that genuinely have nothing to drop (a bare literal).
pub(super) fn noop_io_append() -> Expr {
    send(
        Some(var_ref(Symbol::from("io"))),
        "<<",
        vec![lit_str(String::new())],
        None,
        false,
    )
}

// ── tests ────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn class_call(method: &str, args: Vec<Expr>) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Send { recv: None, method: Symbol::from(method), args, block: None, parenthesized: true })
    }

    fn read_class_call(e: Expr) -> MarkClass {
        let mut c = MarkClass::default();
        macro_shadows(&e, &mut c);
        c
    }

    #[test]
    fn a_class_body_call_whose_effect_cant_be_read_makes_the_class_opaque() {
        let computed = || class_call("computed_name", vec![]);
        assert!(read_class_call(class_call("send", vec![lit_sym(Symbol::from("define_method")), computed()])).opaque);
        assert!(read_class_call(class_call("send", vec![computed(), lit_sym(Symbol::from("label"))])).opaque);
        for m in ["class_eval", "class_exec", "module_eval", "module_exec", "instance_eval", "instance_exec"] {
            assert!(read_class_call(class_call(m, vec![])).opaque, "{m}");
        }
        assert!(read_class_call(class_call("include", vec![computed()])).opaque);
        assert!(read_class_call(class_call("extend", vec![computed()])).opaque);
    }

    #[test]
    fn a_class_body_call_with_literal_names_shadows_them() {
        let c = read_class_call(class_call("send", vec![lit_sym(Symbol::from("attr_reader")), lit_sym(Symbol::from("label"))]));
        assert!(!c.opaque && c.shadows.contains("label"));
        let c = read_class_call(class_call("send", vec![lit_sym(Symbol::from("define_method")), lit_sym(Symbol::from("label"))]));
        assert!(!c.opaque && c.shadows.contains("label"));
        let helpers = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Helpers")] });
        let c = read_class_call(class_call("extend", vec![helpers.clone()]));
        assert!(!c.opaque && c.extends == vec!["Helpers".to_string()]);
        let c = read_class_call(class_call("include", vec![helpers]));
        assert!(!c.opaque && c.shadows.is_empty());
    }

    fn block_call(method: &str, args: Vec<Expr>, params: &[&str], stmts: Vec<Expr>) -> Expr {
        let body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: stmts });
        let block = Expr::new(Span::synthetic(), ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: params.iter().map(|p| Symbol::from(*p)).collect(),
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: crate::expr::BlockStyle::Do,
        });
        Expr::new(Span::synthetic(), ExprNode::Send { recv: None, method: Symbol::from(method), args, block: Some(block), parenthesized: false })
    }

    fn opts(pairs: &[(&str, Expr)]) -> Expr {
        let entries = pairs.iter().map(|(k, v)| (lit_sym(Symbol::from(*k)), v.clone())).collect();
        Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true })
    }

    fn on(recv: Expr, method: &str, args: Vec<Expr>) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: false })
    }

    fn var(name: &str) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(name) })
    }

    #[test]
    fn a_with_options_block_shadows_the_names_its_calls_define() {
        let label = || lit_sym(Symbol::from("label"));
        let to = || opts(&[("to", lit_sym(Symbol::from("inner")))]);
        let c = read_class_call(block_call("with_options", vec![to()], &["o"], vec![on(var("o"), "delegate", vec![label()])]));
        assert!(!c.opaque && c.shadows.contains("label"), "through the param");
        let c = read_class_call(block_call("with_options", vec![to()], &[], vec![class_call("delegate", vec![label()])]));
        assert!(!c.opaque && c.shadows.contains("label"), "implicit receiver");
        // The outer `prefix: true` merges into the inner `delegate`, with the outer `to:`.
        let outer = opts(&[("prefix", Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Bool { value: true } })), ("to", lit_sym(Symbol::from("inner")))]);
        let c = read_class_call(block_call("with_options", vec![outer], &[], vec![class_call("delegate", vec![label()])]));
        assert!(!c.opaque && c.shadows.contains("inner_label"), "{:?}", c.shadows);
        let c = read_class_call(block_call("concerning", vec![lit_sym(Symbol::from("Labels"))], &[], vec![class_call("attr_reader", vec![label()])]));
        assert!(!c.opaque && c.shadows.contains("label"));
    }

    #[test]
    fn a_sent_call_keeps_its_block() {
        let prefix = opts(&[("prefix", lit_sym(Symbol::from("inner")))]);
        let inner = on(var("o"), "delegate", vec![lit_sym(Symbol::from("label")), opts(&[("to", lit_sym(Symbol::from("x")))])]);
        for m in ["send", "public_send", "__send__"] {
            let c = read_class_call(block_call(m, vec![lit_sym(Symbol::from("with_options")), prefix.clone()], &["o"], vec![inner.clone()]));
            assert!(!c.opaque && c.shadows.contains("inner_label"), "{m}: {:?}", c.shadows);
        }
    }

    #[test]
    fn a_block_whose_statements_cant_be_read_makes_the_class_opaque() {
        let other = on(var("x"), "delegate", vec![lit_sym(Symbol::from("label"))]);
        assert!(read_class_call(block_call("with_options", vec![], &["o"], vec![other.clone()])).opaque);
        assert!(read_class_call(block_call("with_options", vec![var("computed")], &["o"], vec![])).opaque);
        assert!(read_class_call(block_call("concerning", vec![], &[], vec![other])).opaque);
    }

    #[test]
    fn a_callback_block_is_the_records_code_not_the_class_body() {
        let body = on(var("article"), "touch", vec![]);
        for m in ["after_create_commit", "before_save", "around_update", "validate"] {
            let c = read_class_call(block_call(m, vec![], &[], vec![body.clone()]));
            assert!(!c.opaque && c.shadows.is_empty(), "{m}");
        }
    }

    #[test]
    fn module_id_for_articles_dir() {
        let id = view_module_id("articles");
        assert_eq!(id.0.as_str(), "Views::Articles");
    }

    #[test]
    fn a_hyphenated_view_directory_yields_a_valid_constant_and_local() {
        assert_eq!(view_module_id("product-item").0.as_str(), "Views::ProductItem");
        assert_eq!(infer_view_arg("_default", "product-item", true, &[]), "product_item");
    }

    #[test]
    fn arg_name_index_is_plural() {
        let n = infer_view_arg("index", "articles", false, &[]);
        assert_eq!(n, "articles");
    }

    #[test]
    fn arg_name_partial_is_singular() {
        let n = infer_view_arg("article", "articles", true, &[]);
        assert_eq!(n, "article");
    }

    #[test]
    fn arg_name_show_is_singular() {
        let n = infer_view_arg("show", "articles", false, &[]);
        assert_eq!(n, "article");
    }
}

/// Does Lexxy render through Rails' `ActionText::Editor` adapter?
///
/// The gem decides at boot (`Lexxy.supports_editor_adapter?`): it uses
/// the adapter when `ActionText::Editor#editor_tag` takes a block, which
/// is rails/rails#56926, and otherwise its own `action_text_tag.rb`
/// (the one that writes `input="<id>_trix_input_<record>"`). Ingest
/// sees no gem source, so the lockfile stands in: Lexxy 0.9.24 or later
/// (the first with the adapter) over Action Text 8.2 or later. That is
/// exact for every released Rails; the one window it misreads is a
/// Rails main revision between the 8.2.0.alpha bump and #56926 (campfire
/// 90b33002's rails 1a02651), which renders the old tag.
pub(crate) fn lexxy_uses_editor_adapter(lock: &crate::gems::Lockfile) -> bool {
    fn at_least(version: Option<&str>, min: &[u64]) -> bool {
        let Some(v) = version else { return false };
        let parts: Vec<u64> = v
            .split(|c: char| c == '.' || c == '-')
            .map_while(|p| p.parse().ok())
            .collect();
        for (i, want) in min.iter().enumerate() {
            let got = parts.get(i).copied().unwrap_or(0);
            if got != *want {
                return got > *want;
            }
        }
        true
    }
    at_least(lock.version_of("lexxy"), &[0, 9, 24]) && at_least(lock.version_of("actiontext"), &[8, 2])
}

/// The instance methods of the modules a gem's load hook mixes into `ActionView::Base`.
pub(crate) fn view_context_helpers(app: &crate::App) -> crate::det::HashSet<String> {
    // Not only the modules the hook names: what those include is in the view too.
    let mut pending: Vec<&crate::ident::ClassId> = app
        .library_classes
        .iter()
        .filter(|c| c.name.0.as_str() == "ActionView::Base")
        .flat_map(|c| c.includes())
        .collect();
    let mut seen = crate::det::HashSet::default();
    let mut out = crate::det::HashSet::default();
    while let Some(module) = pending.pop() {
        if !seen.insert(module.clone()) {
            continue;
        }
        for c in app.library_classes.iter().filter(|c| c.name == *module) {
            out.extend(
                c.methods()
                    .filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.visibility == crate::dialect::MethodVisibility::Public)
                    .map(|m| m.name.as_str().to_string()),
            );
            pending.extend(c.includes());
        }
    }
    out
}

/// See [`ViewCtx::model_lineage`]. Walks each class and its
/// superclasses through [`App::class_parents`], which files
/// `Rooms::Open < Room` among the library classes (its parent being no
/// `ApplicationRecord`), keeping the ones that are models.
fn model_lineage(app: &crate::App) -> crate::det::HashMap<String, Vec<String>> {
    let parents = app.class_parents();
    let models: crate::det::HashSet<&str> = app.models.iter().map(|m| m.name.0.as_str()).collect();
    parents
        .keys()
        .map(|name| {
            let lineage = std::iter::once(*name)
                .chain(crate::app::class_ancestors(&parents, name))
                .filter(|class| models.contains(class))
                .map(|class| app.model_param_key(class))
                .collect();
            (name.to_string(), lineage)
        })
        .collect()
}
