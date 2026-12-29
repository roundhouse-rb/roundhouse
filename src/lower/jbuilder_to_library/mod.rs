//! Lower a `*.json.jbuilder` `View` (parsed-Ruby IR) into a
//! `LibraryClass` whose body is one `module_function`-style class method
//! per template, in the same string-accumulator shape ERB views use:
//!
//!   io = String.new
//!   io << "{"
//!   io << "\"id\":" << JsonBuilder.encode_value(article.id) << ","
//!   io << "\"title\":" << JsonBuilder.encode_value(article.title)
//!   io << "}"
//!   io
//!
//! Module/method naming:
//!   articles/_article.json.jbuilder → Views::Articles.article_json(article)
//!   articles/index.json.jbuilder    → Views::Articles.index_json(articles)
//!   articles/show.json.jbuilder     → Views::Articles.show_json(article)
//!
//! The `_json` suffix disambiguates from the ERB sibling
//! `Views::Articles.article(article)` — the same module hosts both
//! renderers.
//!
//! The four DSL primitives recognized today (real-blog coverage):
//!
//!   1. `json.extract! obj, :a, :b`     → emits one pair per attribute
//!   2. `json.<key> <expr>`             → emits one pair "<key>": <enc>
//!   3. `json.array! @col, partial: P, as: V`
//!                                       → emits a JSON array via P-per-item
//!   4. `json.partial! P, V: <expr>`    → inlines a single method call to P,
//!                                       passing each local by the name
//!                                       P takes it under (`PartialParams`)
//!   5. `json.partial! partial: P, collection: C, as: V`
//!                                       → Jbuilder's own alias for (3)
//!   6. `json.(obj, :a, :b)`            → Ruby's `.()` spelling of (1)
//!   7. `json.<key> do … end`           → one pair whose value is a
//!                                       nested object
//!   8. `json.<key> obj, partial: P, as: V`
//!                                       → one pair whose value is a
//!                                       partial render of ONE object
//!   9. `json.cache! key do … end`      → Jbuilder's fragment cache
//!                                       when it wraps the whole
//!                                       template; otherwise transparent:
//!                                       the block's statements ARE the
//!                                       object's
//!  10. `if c … else … end` and the `if`/`unless` modifiers around any
//!      of the above                    → the same `if`, each branch's
//!                                       pairs appended inside it
//!  11. `begin … rescue … end`          → the same `begin`; a `rescue`
//!                                       first drops a pair the body
//!                                       left half-written
//!  12. `x = <expr>`                    → kept as written, in place; a
//!                                       local the template reads
//!                                       later
//!  13. `json.<key> col do |x| … end`   → one pair whose value is an
//!                                       array, one object per element
//!                                       built by the block
//!  14. `json.array! col do |x| … end`  → the same array, as the whole
//!                                       template
//!  15. `json.partial! @record`         → (4) with the path Rails takes
//!                                       from the record's model
//!                                       (`partial:` and `as:` after
//!                                       the record do not change it,
//!                                       nor does a literal local the
//!                                       partial never reads, such as
//!                                       `cache: true`)
//!
//! (6)-(9) arrived together with campfire's bot API, which is six
//! jbuilder templates written in exactly that dialect.
//!
//! `cache!` is Jbuilder's fragment cache keyed on the record. A template
//! that is one `cache!` around everything it writes is cached as Jbuilder
//! caches it, through the controller's `perform_caching` and
//! `combined_fragment_cache_key` and `JbuilderTemplate`'s read/write pair
//! (`walk_cached_template`); the strict targets' runtime never caches, so
//! there it renders every time. Any other `cache!` (among sibling pairs,
//! nested, with options) is still read transparently: correct output at
//! the wrong cost, the trade the ERB `<% cache %>` takes when it cannot
//! build a key. Reading it as an ordinary `json.<key>` pair, which is
//! what the classifier did before either, was neither: it emitted a
//! literal `"cache!"` key holding the whole record.
//!
//! Still deferred: `json.key_format!`, `json.ignore_nil!` and
//! `json.child!`.

use crate::App;
use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver, Param, View};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, InterpPart, IrHint, LValue, Literal, RescueClause};
use crate::ident::{ClassId, Symbol, VarId};
use crate::span::Span;

mod block_exit;
mod late_value;
mod record_partial;
mod record_value;
mod tree;

use late_value::Late;
use record_partial::Unresolved;
use record_value::{RecordShapes, RecordValue};

use super::view_to_library::{
    build_view_signature, infer_view_arg, insert_framework_stubs, split_view_name, view_module_id,
    PartialStems,
};

/// Bulk entry: lower every json-format view to a `LibraryClass`. Mirrors
/// `lower_views_to_library_classes` for ERB — same registry-merge +
/// body-typing structure; just routes a different DSL.
pub fn lower_jbuilder_to_library_classes(
    views: &[View],
    app: &App,
    extras: Vec<(ClassId, crate::analyze::ClassInfo)>,
) -> Vec<LibraryClass> {
    let partials = std::rc::Rc::new(partial_params(app));
    let direct_helpers = crate::lower::routes::direct_helper_names(app);
    let own_to_param = std::rc::Rc::new(crate::lower::routes::own_to_param_models(&app.models));
    let slugs = crate::lower::route_slugs::RouteSlugs::of(app);
    let mut lcs: Vec<LibraryClass> = views
        .iter()
        .filter(|v| v.jbuilder && !v.analysis_only)
        .map(|v| build_library_class(v, app, &partials, &own_to_param, /*solo=*/ false))
        .collect();

    // Merge: caller extras + framework runtime stubs + the jbuilder LCs
    // themselves (so `Views::Articles.article_json` resolves when
    // referenced from `Views::Articles.index_json`).
    let mut classes: crate::det::HashMap<ClassId, crate::analyze::ClassInfo> =
        crate::det::HashMap::default();
    for (id, info) in extras {
        classes.insert(id, info);
    }
    insert_framework_stubs(&mut classes);
    // The app's OWN route helpers, including the per-format variants
    // (`article_json_path`). `insert_framework_stubs` carries a
    // hardcoded stem list that cannot know them, and an unknown helper
    // types as `Ty::Var` — which the rust emitter reads as "already a
    // Value" and passes straight into `JsonBuilder::encode_value`,
    // where it is a String. `json.url article_url(a, format: :json)` is
    // exactly that call.
    crate::lower::view_to_library::insert_route_helper_stubs(&mut classes, app);
    for lc in &lcs {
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
        // Last-segment alias (e.g. `Articles` → `Views::Articles`) so
        // the typer's bare-Const-path resolver finds the method.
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

    let empty_ivars: crate::det::HashMap<Symbol, crate::ty::Ty> =
        crate::det::HashMap::default();
    // Collect once for every view — `ground_jbuilder_library` walks
    // value-position blank predicates after typing. This batch entry is
    // used by strict targets, which retain their native trim lowering.
    let blank_defs = crate::lower::blank::AppDefinitions::collect(app, false);
    for lc in &mut lcs {
        for method in lc.methods_mut() {
            crate::lower::typing::type_method_body(method, &classes, &empty_ivars);
            // A record standing where a route helper wants an id.
            // `rewrite_path_arg_local` above handles the bare local
            // (`message` in `room_message_url(message)`) by SHAPE, which
            // is all the shape there is before typing; an attribute
            // chain needs the type. campfire's boost partial writes
            // `room_message_url(boost.message.room, boost.message)` and
            // both arguments reached the helper whole, so every boost's
            // `url` read `/rooms/#<Room:0x…>/messages/#<Message:0x…>`.
            // Same pass the controller and test bodies run, for the
            // same reason and with the same idempotence. In-place + skip
            // the follow-up type when the projection is a no-op — the
            // cloning entry re-walked every jbuilder body twice.
            let projected = match &slugs {
                Some(slugs) => slugs.project(&mut method.body),
                None => crate::lower::controller_to_library::rewrites::project_route_helper_ids_in_place(
                    &mut method.body,
                    &direct_helpers,
                    &own_to_param,
                    &Default::default(),
                ),
            };
            if projected {
                crate::lower::typing::type_method_body(method, &classes, &empty_ivars);
            }
        }
        ground_jbuilder_library(lc, &blank_defs, |method| {
            crate::lower::typing::type_method_body(method, &classes, &empty_ivars);
        });
    }
    lcs
}

/// Untyped jbuilder LibraryClasses — method signatures only. The
/// controller lowerer registers these so `Views::X.<action>_json`
/// resolves; body typing is the jbuilder lowerer's job.
pub fn jbuilder_signature_classes(views: &[View], app: &App) -> Vec<LibraryClass> {
    let partials = partial_params(app);
    views
        .iter()
        .filter(|v| v.jbuilder && !v.analysis_only)
        .map(|v| {
            let (module_id, method) = jbuilder_signature_method(v, app, &partials);
            LibraryClass {
                is_module: true,
                ..LibraryClass::new(module_id)
            }.with_methods(vec![method])
        })
        .collect()
}

/// Single-template entry. Ruby/Spinel emit (`emit_lowered_jbuilder_views`)
/// and focused tests use this; every other emitter goes through
/// [`lower_jbuilder_to_library_classes`]. Both call
/// [`ground_jbuilder_library`] so value-position blank predicates are
/// grounded once, in a shared home.
pub fn lower_jbuilder_to_library_class(view: &View, app: &App) -> LibraryClass {
    let partials = std::rc::Rc::new(partial_params(app));
    let own_to_param = std::rc::Rc::new(crate::lower::routes::own_to_param_models(&app.models));
    let mut lc = build_library_class(view, app, &partials, &own_to_param, /*solo=*/ true);
    // `presence` / `present?` / `blank?` in a value
    // (`json.note(widget.note.presence || "none")`): the app-wide blank
    // lowering walks no view, and the Spinel runtime has no such method
    // on String or nil. Ground them as every app body's are.
    let defs = crate::lower::blank::AppDefinitions::collect(app, true);
    ground_jbuilder_library(&mut lc, &defs, type_method_body_solo);
    lc
}

/// Ground `presence` / `present?` / `blank?` in jbuilder value positions
/// on an already-typed library class, then retype any body that changed.
/// Shared by the bulk and single-template entries so a target cannot
/// silently miss the rewrite by picking the other door.
fn ground_jbuilder_library(
    lc: &mut LibraryClass,
    defs: &crate::lower::blank::AppDefinitions,
    mut retype: impl FnMut(&mut MethodDef),
) {
    for method in lc.methods_mut() {
        if crate::lower::blank::ground_jbuilder_values(&mut method.body, defs) {
            retype(method);
        }
    }
}

fn build_library_class(
    view: &View,
    app: &App,
    partials: &std::rc::Rc<PartialParams>,
    own_to_param: &std::rc::Rc<crate::det::HashSet<String>>,
    solo: bool,
) -> LibraryClass {
    // Only the Ruby family lowers each template by itself, and only its runtime has a `Jbuilder`.
    let (type_body, ruby_family) = (solo, solo);
    let (dir, base) = split_view_name(view.name.as_str());
    let stem = base.trim_start_matches('_');
    let is_partial = base.starts_with('_');
    let (module_id, mut method, arg_name, _extra_params, known_models) =
        jbuilder_method_parts(view, app, dir, stem, is_partial, partials);

    // Rewrite `@ivar` → bare `ivar` so the inferred arg / extras
    // read as plain locals. Mirrors the ERB lowerer. A partial's ivar
    // whose name one of its locals takes reads its own parameter
    // (`PartialParams`), so the two stay apart.
    let partial_key = is_partial.then(|| {
        let (mod_path, method) = partial_target(&format!("{dir}/{stem}"), dir, &partials.stems);
        partial_key(&mod_path, &method)
    });
    let mut rewritten = rewrite_ivars_to_locals(&view.body);
    // The request's `params`: the parameter the template's closure gave
    // it (`reads_request_params`). A partial whose callers pass a local
    // named `params` reads that local instead, as Rails' would — and
    // that explicit local must win even when the request-params ivar
    // was renamed to `__rh_ivar_params` to avoid clashing with it.
    let params_param: Option<Symbol> = match &partial_key {
        Some(k) => {
            let explicit = partials
                .params
                .get(k)
                .and_then(|names| names.iter().find(|n| n.as_str() == "params"))
                .cloned();
            if explicit.is_some() {
                explicit
            } else {
                partials
                    .ivars
                    .get(k)
                    .and_then(|ivs| ivs.iter().find(|(iv, _)| iv.as_str() == "params"))
                    .map(|(_, p)| p.clone())
                    .filter(|p| p.as_str() == "params")
            }
        }
        None => method.params.iter().find(|p| p.name.as_str() == "params").map(|p| p.name.clone()),
    };
    if let Some(ivars) = partial_key.as_ref().and_then(|k| partials.ivars.get(k)) {
        let renames: crate::det::HashMap<Symbol, Symbol> = ivars
            .iter()
            .filter(|(iv, p)| crate::naming::safe_local(iv.as_str()) != p.as_str())
            .cloned()
            .collect();
        if !renames.is_empty() {
            let mut body = view.body.clone();
            rename_ivars(&mut body, &renames);
            rewritten = rewrite_ivars_to_locals(&body);
        }
    }
    if let Some(p) = &params_param {
        request_params_to_local(&mut rewritten, p);
    }
    if let Some(names) = partial_key.as_ref().and_then(|k| partials.run_time.get(k)) {
        bare_reads_to_locals(&mut rewritten, names);
    }
    // A partial's `local_assigns[:x]` is its parameter `x`, nil when
    // the caller did not pass it — the ERB lowering's reading.
    if is_partial {
        crate::lower::view_to_library::rewrite_local_assigns_to_locals(&mut rewritten, &[]);
    }

    if let Some(resolved) = block_exit::resolve_next(&rewritten) {
        rewritten = resolved;
    }

    // The record the template's temporal columns are read from: the
    // inferred arg, for a partial only when it is one of its params
    // (a partial whose callers name its local `widget` reads that,
    // and the model is the one the name gives, as the param type).
    let params: Vec<&str> = method.params.iter().map(|p| p.name.as_str()).collect();
    let (arg_name, arg_model) = if arg_name.is_empty() {
        (arg_name, None)
    } else if !is_partial || params.contains(&arg_name.as_str()) {
        let model = model_for_arg(dir, is_partial, stem, app);
        (arg_name, model)
    } else {
        params
            .iter()
            .find_map(|p| match crate::lower::view_to_library::ivar_ty(p, &known_models) {
                crate::ty::Ty::Class { id, .. } => Some((p.to_string(), Some(id.0.as_str().to_string()))),
                _ => None,
            })
            .unwrap_or_default()
    };
    let arg_columns = arg_model.as_deref().map(|m| columns_for_model(m, app)).unwrap_or_default();
    let arg_attributes = arg_model.as_deref().and_then(|m| attribute_names(m, app));
    let ctx = Ctx {
        resource_dir: dir.to_string(),
        accumulator: "io".to_string(),
        arg_name: arg_name.clone(),
        arg_columns,
        arg_attributes,
        direct_helpers: app
            .routes
            .direct_helpers
            .iter()
            .map(|h| h.name.as_str().to_string())
            .collect(),
        models: known_models.iter().cloned().collect(),
        own_to_param: own_to_param.clone(),
        model_columns: std::rc::Rc::new(
            known_models.iter().map(|m| (m.clone(), columns_for_model(m, app))).collect(),
        ),
        temps: Default::default(),
        key_marks: Default::default(),
        sound_merges: Default::default(),
        checked_merges: Default::default(),
        dynamic_extracts: Default::default(),
        bound_names: std::rc::Rc::new({
            let mut names = crate::det::HashSet::default();
            collect_local_names(&rewritten, &mut names);
            names.extend(method.params.iter().map(|p| p.name.clone()));
            names
        }),
        own_locals: std::rc::Rc::new({
            let mut names = crate::det::HashSet::default();
            collect_names(&rewritten, false, &mut names);
            names.extend(method.params.iter().map(|p| p.name.clone()));
            names
        }),
        allocated: Default::default(),
        partials: partials.clone(),
        partial_key,
        template: format!("{dir}/{base}"),
        record_sites: std::rc::Rc::new(record_partial::record_sites(&view.body, &app.models)),
        arg_model: arg_model.clone(),
        item_models: Default::default(),
        late: std::rc::Rc::new(late_value::plan(&rewritten)),
        span_types: std::rc::Rc::new(record_value::span_types(&view.body)),
        record_shapes: std::rc::Rc::new(RecordShapes::build(app)),
    };

    let mut body_stmts: Vec<Expr> = Vec::new();
    body_stmts.push(assign_accumulator_string_new(&ctx.accumulator));
    let recorded = crate::ingest::survey::mark();
    let written = walk_template(&rewritten, &ctx);
    let needed = tree::needed(&rewritten, &ctx);
    let refused = crate::ingest::survey::mark();
    let built = if ruby_family && (needed || written.iter().any(refuses)) { tree::walk(&rewritten, &ctx) } else { None };
    match built {
        Some(tree) => {
            crate::ingest::survey::rewind(recorded);
            body_stmts.extend(tree);
        }
        None => {
            // What the builder could not take is the gap the text has recorded.
            crate::ingest::survey::rewind(refused);
            // Not left to the text alone: it would write a setting as a key.
            if let Some(span) = needed.then(|| tree::set_wrong(&rewritten, !ruby_family)).flatten() {
                body_stmts.push(refuse_builder(span));
            }
            body_stmts.extend(written);
        }
    }
    let mut result = var_ref(Symbol::from(ctx.accumulator.as_str()));
    result.set_hint(Some(IrHint::StringBuilderResult));
    body_stmts.push(result);

    let mut body = seq(body_stmts);
    // File-grain catch-all: whatever the walk-level stamps didn't reach
    // (`io = String.new`, the `{`/`}` wrappers, the trailing `io`)
    // attributes to the template as a whole — same convention as the
    // ERB lowerer.
    body.inherit_span(view.body.span);
    method.body = body;

    if type_body {
        type_method_body_solo(&mut method);
    }

    LibraryClass {
        is_module: true,
        ..LibraryClass::new(module_id)
    }.with_methods(vec![method])
}

fn refuse_builder(span: Span) -> Expr {
    crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
        file: String::new(),
        message: "jbuilder: a builder setting, `child!`, `null!` or a key added to, in a template that also renders a partial or calls the builder in a form the lowering does not recognise".into(),
    });
    unsupported_stmt(span, "jbuilder builder setting beside a call", "the template's object cannot be built")
}

fn refuses(e: &Expr) -> bool {
    if e.diagnostic().is_some() {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || refuses(c));
    found
}

fn jbuilder_signature_method(
    view: &View,
    app: &App,
    partials: &PartialParams,
) -> (ClassId, MethodDef) {
    let (dir, base) = split_view_name(view.name.as_str());
    let stem = base.trim_start_matches('_');
    let is_partial = base.starts_with('_');
    let (module_id, method, _, _, _) =
        jbuilder_method_parts(view, app, dir, stem, is_partial, partials);
    (module_id, method)
}

/// Params + signature for a jbuilder template. The controller lowerer
/// only needs this shape; `build_library_class` then walks the template
/// into `method.body`.
fn jbuilder_method_parts(
    view: &View,
    app: &App,
    dir: &str,
    stem: &str,
    is_partial: bool,
    partials: &PartialParams,
) -> (ClassId, MethodDef, String, Vec<String>, Vec<String>) {
    let module_id = view_module_id(dir);
    let method_stem = match is_partial {
        true => partial_target(&format!("{dir}/{stem}"), dir, &partials.stems).1,
        false => stem.to_string(),
    };
    let method_name = Symbol::from(format!("{method_stem}_json"));

    let known_models: Vec<String> = app
        .models
        .iter()
        .map(|m| m.name.0.as_str().to_string())
        .collect();
    let arg_name = infer_view_arg(stem, dir, is_partial, &known_models);

    // The IVARS THIS TEMPLATE READS decide an action view's parameters,
    // and the NAME CONVENTION is only the fallback.
    //
    // `infer_view_arg` guesses from the stem and directory
    // (`articles/index` -> `articles`), which is right whenever the
    // controller named its ivar after the resource — every real-blog
    // json template — and wrong the moment it did not. campfire's
    // `autocompletable/users/index.json.jbuilder` renders
    // `@page.records`: the guess said `users`, the body read `page`, and
    // the method referenced a local that was never a parameter.
    //
    // Same call the render call site's contract uses
    // (`action_view_ivar_map`, which now carries json), so def site and
    // call site cannot disagree about arity or order. The ivars are
    // the template's CLOSURE (`PartialParams::closures`): its own reads
    // and those of every partial it renders, which it passes on.
    let ivar_params: Vec<Symbol> = if is_partial {
        Vec::new()
    } else {
        partials.closures.get(&view.name).cloned().unwrap_or_else(|| {
            let mut reads = crate::lower::view_to_library::view_read_ivars(&view.body);
            if reads_request_params(&view.body) && !reads.iter().any(|r| r.as_str() == "params") {
                reads.push(Symbol::from("params"));
            }
            reads
        })
    };

    // A PARTIAL's parameters are the locals its callers render it
    // with, then the ivars of its closure (`PartialParams`): Rails
    // binds a partial's locals by the names the call passes, never by
    // the partial's own file name, and a partial reads its renderer's
    // ivars.
    let local_params: Option<&Vec<Symbol>> = if is_partial {
        let (mod_path, method) = partial_target(&format!("{dir}/{stem}"), dir, &partials.stems);
        partials.params.get(&partial_key(&mod_path, &method))
    } else {
        None
    };

    let nil_default = nil_lit();
    let mut params: Vec<Param> = Vec::new();
    if let Some(locals) = local_params {
        params.extend(locals.iter().cloned().map(Param::positional));
    } else if !ivar_params.is_empty() {
        params.extend(ivar_params.iter().cloned().map(Param::positional));
    } else if !arg_name.is_empty() && is_partial {
        // The convention arg is a PARTIAL's fallback only. An action
        // view's render call passes exactly its ivar closure
        // (`action_view_ivar_map`), so a template whose action sets no
        // ivar (`def index; end` beside `json.ok true`) takes nothing:
        // a guessed `gizmos` parameter made the call an ArgumentError.
        params.push(Param::positional(Symbol::from(arg_name.clone())));
    }
    // jbuilder templates today don't reference flash locals; if a
    // future template surfaces `notice` / `alert` we'd plumb extras
    // here the same way view_to_library does.
    let extra_params: Vec<String> = Vec::new();
    for n in &extra_params {
        params.push(Param::with_default(
            Symbol::from(n.clone()),
            nil_default.clone(),
        ));
    }

    // THE SIGNATURE FOLLOWS THE PARAMS, not the stem/dir guess a second
    // time. `build_view_signature` re-derives the arg from the template
    // path — `autocompletable/users/index.json.jbuilder` gives
    // `users: Array[untyped]` — while the params above come from the
    // ivars the template actually reads (`@page.records` -> `page`). The
    // emitted `def self.index_json(page)` was declared
    // `(Array[untyped] users)`, and `Array[untyped]` on a parameter is a
    // claim about REPRESENTATION: spinel took the controller's
    // `sp_Page *` and passed it where an `sp_PolyArray *` was declared.
    // Mirrors what the ERB lowerer already does — one `typed` list feeds
    // both the params and `build_view_signature_from`.
    let signature = if let Some(locals) = local_params.filter(|l| **l != [Symbol::from(arg_name.as_str())]) {
        // A local named as the convention would have named it keeps
        // the convention's type (the model of the partial's
        // directory); any other takes the model its own name gives.
        let key = {
            let (mod_path, method) =
                partial_target(&format!("{dir}/{stem}"), dir, &partials.stems);
            partial_key(&mod_path, &method)
        };
        let ivar_of = |p: &Symbol| {
            partials.ivars.get(&key).and_then(|ivs| ivs.iter().find(|(_, q)| q == p)).map(|(iv, _)| iv.clone())
        };
        let typed: Vec<(String, crate::ty::Ty)> = locals
            .iter()
            .map(|l| {
                let n = l.as_str().to_string();
                let t = if let Some(iv) = ivar_of(l).filter(|iv| iv.as_str() != n) {
                    // A renamed ivar parameter is typed as its ivar.
                    crate::lower::view_to_library::ivar_ty(iv.as_str(), &known_models)
                } else if n == arg_name {
                    crate::lower::view_to_library::record_arg_ty(dir, false, &known_models)
                } else if ivar_of(l).is_some() {
                    template_param_ty(&n, &known_models)
                } else {
                    crate::lower::view_to_library::ivar_ty(&n, &known_models)
                };
                (n, t)
            })
            .collect();
        crate::lower::view_to_library::build_view_signature_from(&typed, &extra_params)
    } else if ivar_params.is_empty() {
        let convention_arg = if is_partial { arg_name.as_str() } else { "" };
        build_view_signature(stem, dir, is_partial, convention_arg, &extra_params, &known_models)
    } else {
        let typed: Vec<(String, crate::ty::Ty)> = ivar_params
            .iter()
            .map(|iv| {
                let n = iv.as_str().to_string();
                let t = template_param_ty(&n, &known_models);
                (n, t)
            })
            .collect();
        crate::lower::view_to_library::build_view_signature_from(&typed, &extra_params)
    };

    let method = MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: method_name,
        receiver: MethodReceiver::Class,
        params,
        body: seq(Vec::new()),
        signature,
        effects: EffectSet::default(),
        enclosing_class: Some(module_id.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    };
    (module_id, method, arg_name, extra_params, known_models)
}

fn type_method_body_solo(method: &mut MethodDef) {
    let mut classes: crate::det::HashMap<ClassId, crate::analyze::ClassInfo> =
        crate::det::HashMap::default();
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
            id: ClassId(enclosing.clone()),
            args: vec![].into(),
        });
    }
    typer.analyze_expr(&mut method.body, &ctx);
}

// ── walker ───────────────────────────────────────────────────────────

#[derive(Clone)]
struct Ctx {
    /// Source directory of the template — `articles` for
    /// `articles/_article.json.jbuilder`. Used by partial resolution
    /// when `json.partial! "post"` (no slash) needs the current dir.
    resource_dir: String,
    /// Name of the accumulator local (`io`). Synthesized at body head;
    /// every appended fragment goes through `accumulator_append`.
    accumulator: String,
    /// Name of the template's main positional arg (`article` for the
    /// `_article` partial; `articles` for `index`). Used to recognize
    /// `json.extract! article, :a, :b` calls so the lowerer can look
    /// up column types on the implied model.
    arg_name: String,
    /// Column-type table for the model that backs `arg_name`. Keyed
    /// by column-name symbol; empty when the arg has no resolvable
    /// model (e.g. layouts, untyped fixtures). Used to route
    /// temporal columns through their storage text (see
    /// `temporal_column_json`) rather than the generic `encode_value`.
    arg_columns: crate::det::HashMap<Symbol, crate::schema::ColumnType>,
    /// The keys Rails' `attributes` answers for the record `arg_name`
    /// names, in order: its model's table columns. `None` when the arg
    /// has no such model, or the model declares an attribute its table
    /// lacks (the attribute API), which `attributes` would also hold.
    arg_attributes: Option<Vec<String>>,
    /// Names declared by `direct :name do |…| … end`, without the
    /// `_path`/`_url` suffix. A direct helper's block parameter is
    /// whatever the CALLER hands it — campfire's `direct
    /// :fresh_user_avatar do |user, options|` reads `user.avatar_token`
    /// and `user.updated_at`, so it wants the RECORD — where a resource
    /// member helper wants the `:id` segment. `rewrite_path_arg_local`
    /// asks this before appending `.id`.
    direct_helpers: crate::det::HashSet<String>,
    /// Every model class the app declares. A route-helper argument
    /// whose last reader NAMES one is a record standing where an id
    /// belongs, and the app's own model list is the evidence — the
    /// alternative is the type, and the ruby emit lowers each jbuilder
    /// template SOLO, with only framework stubs registered, so
    /// `boost.message.room` has no type to ask.
    models: crate::det::HashSet<String>,
    /// The models that define their own `to_param`: a record of one fills a route segment with it, not its id.
    own_to_param: std::rc::Rc<crate::det::HashSet<String>>,
    /// Each of those models' column-type tables, for an element of a
    /// collection the template names by its model (`array!(widgets,
    /// :created_at)` reads `Widget`'s columns as `arg_columns` reads
    /// the template argument's).
    model_columns: std::rc::Rc<
        crate::det::HashMap<String, crate::det::HashMap<Symbol, crate::schema::ColumnType>>,
    >,
    /// Counter for the method's synthesized collection locals
    /// (`__col0`, `__col1`, …), shared by every clone of the template's
    /// `Ctx` so two collection blocks never bind the same name.
    temps: std::rc::Rc<std::cell::Cell<usize>>,
    /// Counter for the marks of keys that may be taken back
    /// (`io_key0`, …), shared the same way. Separate from `temps` so a
    /// template's collection locals keep their names.
    key_marks: std::rc::Rc<std::cell::Cell<usize>>,
    /// The literal `json.merge!` statements (by address) an object
    /// proved sound: top-level in their object, every sibling's keys
    /// known and none of them repeated, except by a later pair the
    /// merge writes in its place (`mark_sound_merges`).
    sound_merges: std::rc::Rc<std::cell::RefCell<crate::det::HashSet<usize>>>,
    /// The `json.merge!` statements (by address) of a value only known
    /// when the template runs, top-level in an object whose other
    /// statements' keys are all known: those keys, which the merge
    /// checks its own against (`mark_sound_merges`, `emit_checked_merge`).
    checked_merges: std::rc::Rc<std::cell::RefCell<crate::det::HashMap<usize, Vec<String>>>>,
    /// The `json.extract!` / `json.call` statements (by address) with
    /// names only known at run time that their object lets be lowered
    /// (`mark_dynamic_extracts`), with what each name may be.
    dynamic_extracts: std::rc::Rc<std::cell::RefCell<crate::det::HashMap<usize, DynamicExtract>>>,
    /// Every name the template binds or reads as a local: its
    /// parameters (an ivar `@merge_hash0` is the parameter
    /// `merge_hash0`), its assignments and block parameters. A
    /// generated local is named apart from these (`fresh_local`).
    bound_names: std::rc::Rc<crate::det::HashSet<Symbol>>,
    own_locals: std::rc::Rc<crate::det::HashSet<Symbol>>,
    /// Every name `fresh_local` has handed out for this template, so
    /// two generated locals are never given the same name.
    allocated: std::rc::Rc<std::cell::RefCell<crate::det::HashSet<Symbol>>>,
    /// Every jbuilder partial's parameters, for the calls this template
    /// makes to them.
    partials: std::rc::Rc<PartialParams>,
    /// This template's own `partial_key` when it is a partial: the
    /// key its ivar parameters are under (`PartialParams::ivar_param`).
    partial_key: Option<(String, String)>,
    /// The template's path under app/views without extensions
    /// (`messages/_message`): what a `json.cache!` key names it by,
    /// where Rails names it by its digest path.
    template: String,
    /// The model of each `json.partial!(record, …)` record, keyed by
    /// the record's span (`record_partial::record_sites`), resolved on
    /// the analyzed template before its ivars become locals.
    record_sites: std::rc::Rc<record_partial::RecordSites>,
    /// The model `arg_name` is a record of, when known.
    arg_model: Option<String>,
    // Not `span_types`: the analyzer types no parameter of a `json` block.
    item_models: crate::det::HashMap<Symbol, String>,
    late: std::rc::Rc<crate::det::HashMap<usize, Late>>,
    /// The analyzer's type of each expression of the template as
    /// written, by span (`record_value::span_types`): the walk reads a
    /// copy whose ivars are locals, which carries no types.
    span_types: std::rc::Rc<crate::det::HashMap<Span, crate::ty::Ty>>,
    /// The app's models as JSON values (`record_value`).
    record_shapes: std::rc::Rc<RecordShapes>,
}

/// Classification of a single top-level statement in a jbuilder
/// template. The walker normalizes recognized DSL Sends into this
/// closed enum; unknown shapes are tagged `Unknown`: refused when they
/// are calls on `json`, an empty append otherwise.
enum JbStmt<'a> {
    /// `json.extract! obj, :a, :b` — N pairs, one per attribute.
    Extract { obj: &'a Expr, attrs: Vec<Symbol> },
    /// `json.<key>(<expr>)` — one pair `"<key>": <enc>`. `parens` is
    /// false for the `json.url article_url(...)` style (no paren on
    /// the json.X call, single positional arg).
    Pair { key: Symbol, value: &'a Expr },
    /// `json.array! @col, partial: P, as: V` — full-template array.
    ArrayPartial {
        collection: &'a Expr,
        partial_path: String,
        item_var: Symbol,
        locals: Vec<(Symbol, &'a Expr)>,
    },
    /// `json.partial! P, V: <expr>, …` — full-template partial call.
    /// `locals` are the names the partial is rendered with, each with
    /// the value the call binds to it (see `partial_locals`).
    Partial {
        partial_path: String,
        locals: Vec<(Symbol, &'a Expr)>,
    },
    /// `json.partial! @record` — the same call, with the path Rails
    /// takes from the record (`to_partial_path`). Resolved at emit time,
    /// where the app's models are known. `locals` are the names of the
    /// literal locals the call passes besides the record, which render
    /// the same output only while the partial never reads them
    /// (`record_partial_resolve`).
    ///
    /// `evals` are the `partial:`, `as:` and `cached:` values that are
    /// not literals, in source order: Ruby evaluates them before the
    /// render, and Jbuilder renders the record's own partial whatever
    /// `partial:` says. An `as:` among them names the local only when
    /// the template runs (`record_partial_call` checks it).
    PartialRecord { arg: &'a Expr, as_name: Option<Symbol>, locals: Vec<Symbol>, evals: Vec<(Symbol, &'a Expr)> },
    /// `json.partial! "widgets/#{kind}", V: <expr>, …` — the same call
    /// with a path built when the template runs: a String with
    /// interpolations and some fixed text (`dynamic_path_parts`).
    /// Resolved at emit time against the app's partials
    /// (`dynamic_partial_call`). `dyn_locals` are the locals whose name
    /// is only known at run time (`type.to_sym => record`), key then
    /// value, in source order.
    PartialDynamic { path: &'a Expr, locals: Vec<(Symbol, &'a Expr)>, dyn_locals: Vec<(&'a Expr, &'a Expr)> },
    /// `json.<key> obj, partial: P, as: V` — one pair whose value is a
    /// partial render of a SINGLE object. The `array!`/`partial!`
    /// siblings above render a collection and own the whole template;
    /// this one is a pair like any other and composes with them.
    PairPartial {
        key: Symbol,
        partial_path: String,
        arg: &'a Expr,
        as_name: Symbol,
        locals: Vec<(Symbol, &'a Expr)>,
    },
    /// `json.<key> do … end` — one pair whose value is a nested object,
    /// built by re-entering the object walker on the block's body.
    Nested { key: Symbol, body: &'a Expr },
    /// `if c … else … end`, `unless`, or a statement under an `if` /
    /// `unless` modifier — the same branch, its pairs appended inside
    /// it. (`unless` ingests as an `If` with the branches swapped.)
    Cond {
        cond: &'a Expr,
        then_branch: &'a Expr,
        else_branch: &'a Expr,
    },
    /// `begin … rescue … end` (no `else`, no `ensure`) — the same
    /// `begin`, the body's pairs and each `rescue`'s appended inside it.
    Guarded {
        body: &'a Expr,
        rescues: &'a [RescueClause],
    },
    /// `x = <expr>` — a template local. Emitted as written; it adds
    /// no pair.
    Local,
    /// `json.<key> col do |x| … end` — one pair whose value is an array
    /// with one element per member of `col`, each built by the block.
    PairBlock {
        key: Symbol,
        collection: &'a Expr,
        item_var: Symbol,
        body: &'a Expr,
    },
    /// `json.array! col do |x| … end` — the same array as the whole
    /// template.
    ArrayBlock {
        collection: &'a Expr,
        item_var: Symbol,
        body: &'a Expr,
    },
    /// `json.array! col, :a, :b` — the same array, each element the
    /// object `json.extract!(element, :a, :b)` writes.
    ArrayExtract {
        collection: &'a Expr,
        attrs: Vec<Symbol>,
    },
    /// `Recv.call(args) do … end` on anything but `json`, whose block
    /// reaches `json` — a tenant scope, `I18n.with_locale`, a gem
    /// helper. The call stays as written; its block's pairs belong to
    /// the enclosing object, as the block runs with the same builder.
    Around { call: &'a Expr, body: &'a Expr },
    /// The same, but with a block the lowerer cannot rebuild (a block
    /// parameter named `json`, or a block argument that is not a
    /// literal block). Reported, never dropped.
    AroundUnlowered,
    /// `json.merge!(hash)` — the hash's pairs join this object. A
    /// literal Hash with literal keys is its pairs, written at compile
    /// time; any other value is walked when the template runs.
    Merge { value: &'a Expr },
    /// `json.extract!(obj, *attrs)` / `json.(obj, params[:f])`: an
    /// attribute list that is not all literal names, so the keys are
    /// not known when the template is lowered. Jbuilder writes one pair
    /// per name, whatever the list holds. Lowered when the object's
    /// model and its other keys are known (`mark_dynamic_extracts`),
    /// refused otherwise, never dropped. `obj` is None for the
    /// `json.array!(col, *attrs)` form, which is always refused. `src`
    /// is the statement, which `Ctx::dynamic_extracts` is keyed by.
    ExtractDynamic { obj: Option<&'a Expr>, args: &'a [Expr], src: &'a Expr },
    /// `json.array! col, :a, fields: :b`: a Hash among the arguments that
    /// is not `partial:` + `as:` options. Jbuilder takes it for an
    /// attribute name and raises (`TypeError: {fields: :b} is not a
    /// symbol nor a string`). Reported, never dropped.
    ArrayHashArgument,
    /// Unrecognized DSL or non-Send statement. A call on `json` is
    /// refused where it stands; anything else surfaces as an empty io
    /// append so the lowered body stays well-formed.
    Unknown,
}

fn walk_template(body: &Expr, ctx: &Ctx) -> Vec<Expr> {
    if let Some(cached) = walk_cached_template(body, ctx) {
        return cached;
    }
    emit_object(&flatten_cache_blocks(stmts_of(body)), ctx)
}

/// A template that is ONE `json.cache! key do … end` around everything
/// it writes (campfire's message, boost and user partials): Jbuilder's
/// fragment cache, as `JbuilderTemplate#cache!` runs it.
///
/// ```ruby
/// if ActionView::ViewHelpers.jbuilder_caching?
///   k = ActionView::ViewHelpers.jbuilder_cache_key("messages/_message", message)
///   hit = ActionView::ViewHelpers.jbuilder_fragment_read(k)
///   if hit.nil?
///     cap = String.new
///     … the block's object, into cap …
///     io << ActionView::ViewHelpers.jbuilder_fragment_write(k, cap)
///   else
///     io << hit
///   end
/// else
///   … the block's object, into io …
/// end
/// ```
///
/// The cached value is the object's JSON text where Jbuilder caches the
/// object's Hash: the template writes nothing else, so the two are the
/// same fragment. The key is built only when the controller caches, as
/// Jbuilder builds it only then (an app's `combined_fragment_cache_key`
/// may read the request). A `cache!` among other statements, with
/// options, or nested, stays transparent (`flatten_cache_blocks`): the
/// block renders every time.
fn walk_cached_template(body: &Expr, ctx: &Ctx) -> Option<Vec<Expr>> {
    let stmts = stmts_of(body);
    let [only] = stmts.as_slice() else { return None };
    let ExprNode::Send { recv: Some(recv), method, args, block: Some(block), .. } = &*only.node else {
        return None;
    };
    if method.as_str() != "cache!" || !is_json_receiver(recv) {
        return None;
    }
    let [key] = args.as_slice() else { return None };
    if matches!(&*key.node, ExprNode::Hash { .. }) {
        return None;
    }
    let ExprNode::Lambda { body: inner, .. } = &*block.node else { return None };
    let inner_stmts = flatten_cache_blocks(stmts_of(inner));

    let n = ctx.temps.get();
    ctx.temps.set(n + 1);
    let key_var = fresh_local(&format!("__jb_key{n}"), ctx);
    let hit_var = fresh_local(&format!("__jb_hit{n}"), ctx);
    let cap = format!("__jb_io{n}");
    let cap_ctx = Ctx { accumulator: cap.clone(), ..ctx.clone() };

    let helpers = || const_path(&[Symbol::from("ActionView"), Symbol::from("ViewHelpers")]);
    let assign = |name: &Symbol, value: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value },
        )
    };
    let if_expr = |cond: Expr, then_branch: Expr, else_branch: Expr| {
        Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch, else_branch })
    };

    let mut miss = vec![assign_accumulator_string_new(&cap)];
    miss.extend(emit_object(&inner_stmts, &cap_ctx));
    let mut cap_result = var_ref(Symbol::from(cap.as_str()));
    cap_result.set_hint(Some(IrHint::StringBuilderResult));
    miss.push(io_append_call(
        &ctx.accumulator,
        send(Some(helpers()), "jbuilder_fragment_write", vec![var_ref(key_var.clone()), cap_result], None, true),
    ));
    let cached = seq(vec![
        assign(
            &key_var,
            send(
                Some(helpers()),
                "jbuilder_cache_key",
                vec![lit_str(ctx.template.clone()), key.clone()],
                None,
                true,
            ),
        ),
        assign(
            &hit_var,
            send(Some(helpers()), "jbuilder_fragment_read", vec![var_ref(key_var.clone())], None, true),
        ),
        if_expr(
            send(Some(var_ref(hit_var.clone())), "nil?", Vec::new(), None, false),
            seq(miss),
            io_append_call(&ctx.accumulator, var_ref(hit_var.clone())),
        ),
    ]);
    let uncached = seq(emit_object(&inner_stmts, ctx));
    Some(vec![if_expr(
        send(Some(helpers()), "jbuilder_caching?", Vec::new(), None, false),
        cached,
        uncached,
    )])
}

/// A template body's top-level statements. A one-statement template is
/// a bare Send rather than a `Seq`.
fn stmts_of(body: &Expr) -> Vec<&Expr> {
    match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    }
}

/// Splice `json.cache! key do … end` blocks open, recursively. The
/// cache is not modeled (see the module header); its block's statements
/// belong to the enclosing object, and flattening them here — before
/// classification — is what keeps `emit_object`'s comma bookkeeping
/// counting real pairs.
fn flatten_cache_blocks(stmts: Vec<&Expr>) -> Vec<&Expr> {
    let mut out: Vec<&Expr> = Vec::new();
    for stmt in stmts {
        match cache_block_body(stmt) {
            Some(body) => out.extend(flatten_cache_blocks(stmts_of(body))),
            None => out.push(stmt),
        }
    }
    out
}

/// Whether evaluating `e` only answers: no assignment, no block, no `!` method.
fn only_reads(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Assign { .. } | ExprNode::OpAssign { .. } | ExprNode::MultiAssign { .. } | ExprNode::Lambda { .. } => return false,
        ExprNode::Send { method, .. } if method.as_str() == "raise" => return false,
        ExprNode::Send { method, .. } if method.as_str().len() > 1 && method.as_str().ends_with(['!', '=']) && !matches!(method.as_str(), "==" | "!=" | "<=" | ">=" | "===") => return false,
        ExprNode::Send { method, .. } if method.as_str() == "<<" => return false,
        _ => {}
    }
    let mut ok = true;
    e.node.for_each_child(&mut |c| ok = ok && only_reads(c));
    ok
}

/// The block body of a `json.cache! … do … end`, or None for anything
/// else. `cache!` with no block is not this shape and stays Unknown.
fn cache_block_body(stmt: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv: Some(recv), method, args, block: Some(block), .. } = &*stmt.node else {
        return None;
    };
    // `cache_if!` too: its condition only says whether the block's JSON is kept, unless reading it does something.
    let conditional = method.as_str() == "cache_if!" && args.first().is_some_and(only_reads);
    if !(method.as_str() == "cache!" || conditional) || !is_json_receiver(recv) {
        return None;
    }
    let ExprNode::Lambda { body, .. } = &*block.node else {
        return None;
    };
    Some(body)
}

fn emit_object(raw_stmts: &[&Expr], ctx: &Ctx) -> Vec<Expr> {
    emit_object_filled(raw_stmts, ctx).0
}

/// `emit_object`, and whether every run of it writes at least one pair.
/// `false` when that is only known at run time: a pair under a
/// condition, a whole-template partial (whose own pairs may be
/// conditional), or no pair at all. A whole-template array is always a
/// value.
fn emit_object_filled(raw_stmts: &[&Expr], ctx: &Ctx) -> (Vec<Expr>, bool) {
    let classified: Vec<JbStmt<'_>> = raw_stmts.iter().map(|s| classify(s)).collect();

    // Whole-template DSL forms (single stmt covers the entire JSON
    // body) — array! and partial! produce a top-level array or method
    // call respectively, no `{}` wrap. Template locals around that one
    // statement stay where they are and do not count.
    let mut dsl = classified
        .iter()
        .enumerate()
        .filter(|(_, c)| !matches!(c, JbStmt::Local));
    if let (Some((index, only)), None) = (dsl.next(), dsl.next()) {
        // Synthesis choke point (whole-template forms): everything
        // emitted for the single DSL statement attributes back to it.
        let src_span = raw_stmts[index].span;
        // An array is a value even when it is empty (`_array` sets
        // `[]`); a partial's object is empty when the partial may set
        // nothing.
        let filled = match only {
            JbStmt::ArrayPartial { .. } | JbStmt::ArrayBlock { .. } | JbStmt::ArrayExtract { .. } => true,
            JbStmt::Partial { partial_path, .. } => partial_always_filled(partial_path, ctx),
            JbStmt::PartialDynamic { path, .. } => {
                let candidates = dynamic_partial_candidates(path, &ctx.resource_dir, &ctx.partials.paths);
                !candidates.is_empty() && candidates.iter().all(|c| partial_always_filled(c, ctx))
            }
            _ => false,
        };
        let whole = match only {
            JbStmt::ArrayPartial { collection, partial_path, item_var, locals } => {
                let (mut stmts, over) = bind_rendered(collection, locals, ctx);
                let (bound, locals) = bind_partial_locals(locals, item_var, ctx);
                stmts.extend(bound);
                stmts.extend(emit_array_partial(&over, partial_path, item_var, &locals, ctx));
                Some(stmts)
            }
            JbStmt::Partial { partial_path, locals } => {
                let locals = locals.iter().map(|(k, v)| (k.clone(), (*v).clone())).collect();
                Some(emit_partial_call(partial_path, locals, ctx))
            }
            JbStmt::ArrayBlock { collection, item_var, body } => {
                Some(emit_array_block(collection, item_var, body, ctx))
            }
            JbStmt::ArrayExtract { collection, attrs } => Some(emit_array_extract(collection, attrs, ctx)),
            JbStmt::PartialRecord { arg, as_name, locals, evals } => {
                record_partial_resolve(arg, as_name.as_ref(), locals, ctx)
                    .ok()
                    .map(|branches| {
                        let (mut stmts, call) = record_partial_call(arg, &branches, evals, ctx);
                        stmts.push(io_append_call(&ctx.accumulator, call));
                        stmts
                    })
            }
            JbStmt::PartialDynamic { path, locals, dyn_locals } => {
                let locals: Vec<(Symbol, Expr)> = locals.iter().map(|(k, v)| (k.clone(), (*v).clone())).collect();
                let dyn_locals: Vec<(Expr, Expr)> = dyn_locals.iter().map(|(k, v)| ((*k).clone(), (*v).clone())).collect();
                dynamic_partial_call(path, &locals, &dyn_locals, |v| v.clone(), ctx).map(|(mut stmts, call)| {
                    stmts.push(io_append_call(&ctx.accumulator, call));
                    stmts
                })
            }
            _ => None,
        };
        if let Some(mut whole) = whole {
            for e in &mut whole {
                e.inherit_span(src_span);
            }
            let mut out: Vec<Expr> = Vec::new();
            for (i, src) in raw_stmts.iter().enumerate() {
                if i == index {
                    out.append(&mut whole);
                } else {
                    out.push(emit_local(src, ctx));
                }
            }
            return (out, filled);
        }
    }

    // Object form — wrap accumulated pair-emitting statements in
    // `{` … `}`. Comma is inserted between pairs; the lowerer knows
    // statically whether a pair is the first, except after a branch
    // that may or may not have emitted one (`Sep::Unknown`).
    let mut out: Vec<Expr> = Vec::new();
    out.push(io_append_lit(&ctx.accumulator, "{"));
    mark_dynamic_extracts(&classified, raw_stmts, ctx);
    mark_sound_merges(&classified, raw_stmts, ctx);
    let end = emit_pairs(&classified, raw_stmts, ctx, &mut out, Sep::First);
    out.push(io_append_lit(&ctx.accumulator, "}"));
    // A statement the walker could not lower is refused or written as
    // nothing, so an empty object there says nothing about what
    // Jbuilder sets: such an object is left as it was, not taken for
    // BLANK.
    (out, end == Sep::After || has_unlowered(raw_stmts, ctx))
}

/// Whether an object's statements, or a branch of them, include one
/// the walker refuses or writes as an empty append (`JbStmt::Unknown`).
fn has_unlowered(stmts: &[&Expr], ctx: &Ctx) -> bool {
    stmts.iter().any(|s| match classify(s) {
        // Not every unknown statement: one that never reaches `json` sets nothing under Jbuilder either.
        JbStmt::Unknown => mentions_json(s) || leaves_block(s),
        JbStmt::ArrayPartial { .. }
        | JbStmt::ArrayBlock { .. }
        | JbStmt::ArrayExtract { .. } => true,
        JbStmt::PartialRecord { arg, as_name, locals, .. } => {
            record_partial_resolve(arg, as_name.as_ref(), &locals, ctx).is_err()
        }
        JbStmt::PartialDynamic { path, .. } => {
            dynamic_partial_candidates(path, &ctx.resource_dir, &ctx.partials.paths).is_empty()
        }
        JbStmt::Cond { then_branch, else_branch, .. } => {
            has_unlowered(&branch_stmts(then_branch), ctx) || has_unlowered(&branch_stmts(else_branch), ctx)
        }
        JbStmt::Guarded { body, rescues } => {
            has_unlowered(&branch_stmts(body), ctx)
                || rescues.iter().any(|r| has_unlowered(&branch_stmts(&r.body), ctx))
        }
        JbStmt::Around { body, .. } => has_unlowered(&branch_stmts(body), ctx),
        JbStmt::ExtractDynamic { src, .. } => !ctx.dynamic_extracts.borrow().contains_key(&(src as *const Expr as usize)),
        JbStmt::AroundUnlowered | JbStmt::ArrayHashArgument => true,
        JbStmt::Merge { value } => !merge_lowers(s, value, ctx),
        _ => false,
    })
}

/// Whether the next pair of an object takes a `,` before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sep {
    /// No pair yet: no comma.
    First,
    /// At least one pair on every path here: a comma.
    After,
    /// Some paths emitted a pair and some did not (a conditional with
    /// pairs in one branch only): decided when the template runs.
    Unknown,
}

/// The comma before a pair, per `sep`. `Unknown` asks the accumulator
/// (`io << "," if !io.end_with?("{")`):
/// the object's pairs are the only thing appended after its `{`, and
/// no complete JSON value ends in `{`, so the last character is `{`
/// exactly when no pair has been emitted yet.
fn push_separator(out: &mut Vec<Expr>, ctx: &Ctx, sep: Sep) {
    match sep {
        Sep::First => {}
        Sep::After => out.push(io_append_lit(&ctx.accumulator, ",")),
        Sep::Unknown => {
            let opened = send(
                Some(var_ref(Symbol::from(ctx.accumulator.as_str()))),
                "end_with?",
                vec![lit_str("{".to_string())],
                None,
                true,
            );
            out.push(Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: send(Some(opened), "!", Vec::new(), None, false),
                    then_branch: io_append_lit(&ctx.accumulator, ","),
                    else_branch: seq(Vec::new()),
                },
            ));
        }
    }
}

/// The pairs of a partial rendered inside an object, merged into it:
///
///   io_part0 = Views::Widgets.gadget_json(gadget)
///   if io_part0.length > 2
///     io << "," if !(io.end_with?("{"))
///     io << io_part0[1, io_part0.length - 2]
///   end
///
/// The partial's object without its braces is its pairs; a partial that
/// sets nothing renders `{}` and adds none. Answers the comma state
/// after it.
fn emit_merged_partial(call: Expr, ctx: &Ctx, out: &mut Vec<Expr>, sep: Sep) -> Sep {
    let n = ctx.key_marks.get();
    ctx.key_marks.set(n + 1);
    let part = Symbol::from(format!("{}_part{n}", ctx.accumulator));
    out.push(Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: LValue::Var { id: VarId(0), name: part.clone() }, value: call },
    ));
    let length = || send(Some(var_ref(part.clone())), "length", Vec::new(), None, false);
    let int = |value: i64| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value } });
    let mut then = Vec::new();
    push_separator(&mut then, ctx, sep);
    let inner = send(
        Some(var_ref(part.clone())),
        "[]",
        vec![int(1), send(Some(length()), "-", vec![int(2)], None, false)],
        None,
        false,
    );
    then.push(io_append_call(&ctx.accumulator, inner));
    out.push(Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(Some(length()), ">", vec![int(2)], None, false),
            then_branch: seq(then),
            else_branch: seq(Vec::new()),
        },
    ));
    if sep == Sep::After { Sep::After } else { Sep::Unknown }
}

/// A statement the lowering cannot write, carrying the report: the
/// survey lists it and the Ruby emit raises it where it stood.
fn unsupported_stmt(span: Span, construct: &str, detail: &str) -> Expr {
    let mut e = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
    e.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
        target: None,
        construct: Symbol::from(construct),
        detail: detail.to_string(),
    }));
    e
}

/// `io.length`.
fn io_length(ctx: &Ctx) -> Expr {
    send(Some(var_ref(Symbol::from(ctx.accumulator.as_str()))), "length", Vec::new(), None, false)
}

/// `io.slice!(mark, io.length) if io.end_with?("{}")`: drop what was
/// appended since `mark` when it ends in an empty object. Only the
/// object just written can end there: a non-empty object ends in a
/// value and its `}`, never in `{}`.
fn drop_blank_object(mark: Symbol, ctx: &Ctx) -> Expr {
    let io = || var_ref(Symbol::from(ctx.accumulator.as_str()));
    Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(Some(io()), "end_with?", vec![lit_str("{}".to_string())], None, true),
            then_branch: send(Some(io()), "slice!", vec![var_ref(mark), io_length(ctx)], None, true),
            else_branch: seq(Vec::new()),
        },
    )
}

/// The records a pair's value writes as `as_json` does: `Some(None)` for
/// a reader whose class the row decides and no closed set names.
fn pair_record(value: &Expr, ctx: &Ctx) -> Option<Option<RecordValue>> {
    ctx.span_types
        .get(&value.span)
        .and_then(|t| ctx.record_shapes.of_ty(t))
        .map(Some)
        // An association reader the analyzer left untyped (a polymorphic
        // one): its records as the reader on the owner's model answers them.
        .or_else(|| association_read(value, ctx))
}

/// A pair's value appended to the accumulator.
fn push_pair_value(value: &Expr, src: &Expr, ctx: &Ctx, out: &mut Vec<Expr>) {
    if let Some(record) = pair_record(value, ctx) {
        let value = rewrite_h_escape(&rewrite_route_helpers(value, ctx));
        out.extend(record_value_or_refusal(value, record.as_ref(), src.span, ctx));
    } else {
        let encoded = temporal_column_read(value, ctx)
            .and_then(|(obj, col)| match ctx.arg_columns.get(&col)? {
                // Not from the column alone: `.utc` of a time of day may be on another day than 2000-01-01.
                crate::schema::ColumnType::Clock => Some(clock_json(value.clone())),
                ty => temporal_column_json(&obj, &col, ty),
            })
            .unwrap_or_else(|| {
                json_builder_encode(rewrite_h_escape(&rewrite_route_helpers(value, ctx)))
            });
        out.push(io_append_call(&ctx.accumulator, encoded));
    }
}

/// `json.array!(values)`, one positional and no block: `classify` has no
/// form for it outside this lowering.
fn plain_array_value(stmt: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*stmt.node else { return None };
    if !is_json_receiver(recv) || method.as_str() != "array!" {
        return None;
    }
    let [value] = args.as_slice() else { return None };
    extract_hash(value).is_none().then_some(value)
}

/// The statement as an array value, for [`conditional_array`].
fn is_array_value(stmt: &Expr) -> bool {
    plain_array_value(stmt).is_some()
        || matches!(
            classify(stmt),
            JbStmt::ArrayPartial { .. } | JbStmt::ArrayBlock { .. } | JbStmt::ArrayExtract { .. }
        )
}

/// A key block whose only statement is an `if`/`unless` with one
/// `json.array!` on either side and nothing else: the array is the key's
/// value when that side runs, and a side with no array sets nothing.
/// `None` for any other body, including a side with more statements,
/// which `emit_object_filled` handles as an object.
fn conditional_array(body: &Expr) -> Option<(&Expr, Option<&Expr>, Option<&Expr>)> {
    let stmts = flatten_cache_blocks(stmts_of(body));
    let [only] = stmts.as_slice() else { return None };
    let JbStmt::Cond { cond, then_branch, else_branch } = classify(only) else { return None };
    fn side(branch: &Expr) -> Option<Option<&Expr>> {
        match branch_stmts(branch).as_slice() {
            [] => Some(None),
            [stmt] if is_array_value(stmt) => Some(Some(*stmt)),
            _ => None,
        }
    }
    let (then_array, else_array) = (side(then_branch)?, side(else_branch)?);
    (then_array.is_some() || else_array.is_some()).then_some((cond, then_array, else_array))
}

/// A key block whose `json` calls are all `json.array!`, under any
/// nesting of `if`/`unless`, beside statements that do not touch the
/// builder (`record.save!`, a local): the array is the key's value on the
/// path where it runs, and the key is left out on a path with none
/// (`_merge_block` answers BLANK, `_set_value` skips it). At most one
/// array on any path: a second would merge into the first
/// (`_merge_values`), which this does not model. The one-`if` shape is
/// [`conditional_array`]'s.
fn array_valued_block(body: &Expr) -> bool {
    /// `Some(true)` when the statements write one array on some path,
    /// `Some(false)` when they write nothing, `None` when they are not
    /// this shape.
    fn arrays(stmts: &[&Expr]) -> Option<bool> {
        let mut seen = false;
        for stmt in stmts {
            let has = if is_array_value(stmt) {
                true
            } else {
                match classify(stmt) {
                    JbStmt::Cond { cond, then_branch, else_branch } => {
                        if mentions_json(cond) {
                            return None;
                        }
                        arrays(&branch_stmts(then_branch))? | arrays(&branch_stmts(else_branch))?
                    }
                    JbStmt::Local | JbStmt::Unknown if !mentions_json(stmt) && !leaves_block(stmt) => false,
                    _ => return None,
                }
            };
            if has && seen {
                return None;
            }
            seen |= has;
        }
        Some(seen)
    }
    arrays(&flatten_cache_blocks(stmts_of(body))) == Some(true)
}

/// Whether `stmt` leaves the key block early: a `next`, `break` or `redo`
/// outside a block or loop of its own, or a `return` anywhere. Under
/// Jbuilder a `next` ends the key's block alone; written into the lowered
/// code it would end whatever encloses it there (an `array!` element's
/// block, or no block at all), so one `block_exit` leaves is refused.
fn leaves_block(stmt: &Expr) -> bool {
    fn walk(e: &Expr, in_block: bool) -> bool {
        match &*e.node {
            ExprNode::Return { .. } => return true,
            ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Redo if !in_block => return true,
            _ => {}
        }
        let in_block = in_block || matches!(&*e.node, ExprNode::Lambda { .. } | ExprNode::While { .. });
        let mut found = false;
        e.node.for_each_child(&mut |c| found |= walk(c, in_block));
        found
    }
    walk(stmt, false)
}

fn statement_leaves_block(classified: &JbStmt<'_>, stmt: &Expr) -> bool {
    match classified {
        JbStmt::Cond { cond, .. } => leaves_block(cond),
        JbStmt::PairBlock { collection, .. } | JbStmt::ArrayBlock { collection, .. } => leaves_block(collection),
        JbStmt::Guarded { .. } | JbStmt::Nested { .. } | JbStmt::Around { .. } => false,
        _ => leaves_block(stmt),
    }
}

fn refuse_block_exit(span: Span) -> Expr {
    crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
        file: String::new(),
        message: "jbuilder: a `next`, `break`, `redo` or `return` the lowering cannot follow".to_string(),
    });
    unsupported_stmt(
        span,
        "jbuilder block exit",
        "only a `next` that is a statement of a block `json` is given, or of a condition in it, is lowered",
    )
}

/// The statements of an [`array_valued_block`], in order: each array as
/// its value, each `if` with its branches, and every other statement as
/// written, so it runs as it does under Jbuilder.
fn array_valued_appends(stmts: &[&Expr], ctx: &Ctx) -> Vec<Expr> {
    let mut out = Vec::new();
    for (i, stmt) in stmts.iter().enumerate() {
        let start = out.len();
        if let (Some(Late::AfterRest), Some(value)) = (late_of(stmt, ctx), plain_array_value(stmt)) {
            let (bind, read) = bind_late_value(value, ctx);
            out.push(bind);
            out.extend(array_valued_appends(&stmts[i + 1..], ctx));
            out.extend(plain_array_appends(&read, stmt.span, ctx));
            for e in &mut out[start..] {
                e.inherit_span(stmt.span);
            }
            return out;
        }
        if is_array_value(stmt) {
            out.extend(array_value_appends(stmt, ctx));
        } else if let JbStmt::Cond { cond, then_branch, else_branch } = classify(stmt) {
            out.push(Expr::new(
                stmt.span,
                ExprNode::If {
                    cond: cond.clone(),
                    then_branch: seq(array_valued_appends(&branch_stmts(then_branch), ctx)),
                    else_branch: seq(array_valued_appends(&branch_stmts(else_branch), ctx)),
                },
            ));
        } else {
            out.push(emit_local(stmt, ctx));
        }
        for e in &mut out[start..] {
            e.inherit_span(stmt.span);
        }
    }
    out
}

/// `value`, read once, as an array that `array!` answers `[]` for when it
/// is nil (Jbuilder's `array!`); `emit` writes the rest. The block and
/// extract forms bind and guard their collection themselves.
fn nil_collection_guard(value: &Expr, ctx: &Ctx, emit: impl FnOnce(Expr) -> Vec<Expr>) -> Vec<Expr> {
    let prepared = rewrite_h_escape(&rewrite_route_helpers(value, ctx));
    let mut out = Vec::new();
    let read = match &*prepared.node {
        ExprNode::Var { .. } | ExprNode::Ivar { .. } => prepared,
        _ => {
            let n = ctx.temps.get();
            ctx.temps.set(n + 1);
            let name = fresh_local(&format!("__val{n}"), ctx);
            out.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value: prepared },
            ));
            let mut read = var_ref(name);
            read.span = value.span;
            read.ty = value.ty.clone();
            read
        }
    };
    out.push(Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(Some(read.clone()), "nil?", Vec::new(), None, false),
            then_branch: io_append_lit(&ctx.accumulator, "[]"),
            else_branch: seq(emit(read)),
        },
    ));
    out
}

fn plain_array_appends(value: &Expr, span: Span, ctx: &Ctx) -> Vec<Expr> {
    let record = pair_record(value, ctx);
    nil_collection_guard(value, ctx, |read| match record {
        Some(record) => record_value_or_refusal(read, record.as_ref(), span, ctx),
        None => vec![io_append_call(&ctx.accumulator, json_builder_encode(read))],
    })
}

fn late_of(stmt: &Expr, ctx: &Ctx) -> Option<Late> {
    ctx.late.get(&(stmt as *const Expr as usize)).copied()
}

fn bind_late_value(value: &Expr, ctx: &Ctx) -> (Expr, Expr) {
    let n = ctx.temps.get();
    ctx.temps.set(n + 1);
    let name = fresh_local(&format!("jb_late{n}"), ctx);
    let bind = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: name.clone() },
            value: rewrite_h_escape(&rewrite_route_helpers(value, ctx)),
        },
    );
    let mut read = var_ref(name);
    read.span = value.span;
    read.ty = value.ty.clone();
    (bind, read)
}

fn refuse_late_value(span: Span) -> Expr {
    crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
        file: String::new(),
        message: "jbuilder: a value the template changes after handing it to `json`, from outside the call's own statements"
            .to_string(),
    });
    unsupported_stmt(
        span,
        "jbuilder value changed later",
        "Jbuilder serializes the value when the template ends; only a change in the statements that follow the call in its own block is lowered",
    )
}

/// What one array statement of a [`conditional_array`] appends.
fn array_value_appends(stmt: &Expr, ctx: &Ctx) -> Vec<Expr> {
    if late_of(stmt, ctx) == Some(Late::Refused) {
        return vec![refuse_late_value(stmt.span)];
    }
    if let Some(value) = plain_array_value(stmt) {
        return plain_array_appends(value, stmt.span, ctx);
    }
    match classify(stmt) {
        JbStmt::ArrayPartial { collection, partial_path, item_var, locals } => {
            let (mut stmts, over) = bind_rendered(collection, &locals, ctx);
            let (bound, locals) = bind_partial_locals(&locals, &item_var, ctx);
            stmts.extend(bound);
            stmts.extend(nil_collection_guard(&over, ctx, |read| emit_array_partial(&read, &partial_path, &item_var, &locals, ctx)));
            stmts
        }
        JbStmt::ArrayBlock { collection, item_var, body } => emit_array_block(collection, &item_var, body, ctx),
        JbStmt::ArrayExtract { collection, attrs } => emit_array_extract(collection, &attrs, ctx),
        _ => Vec::new(),
    }
}

/// The statements of an `if` branch. A missing `else` (and the empty
/// side of a modifier) ingests as `nil`, which has no pairs.
fn branch_stmts(branch: &Expr) -> Vec<&Expr> {
    match &*branch.node {
        ExprNode::Lit { value: Literal::Nil } => Vec::new(),
        _ => flatten_cache_blocks(stmts_of(branch)),
    }
}

/// Append the pairs of an object's statements to `out`, starting from
/// `sep`, and answer the separator state after them.
fn emit_pairs(
    classified: &[JbStmt<'_>],
    raw_stmts: &[&Expr],
    ctx: &Ctx,
    out: &mut Vec<Expr>,
    mut sep: Sep,
) -> Sep {
    // The pairs a merge has already rendered with its own keys, through
    // this statement.
    let mut rendered_through: Option<usize> = None;
    for (i, (stmt, src)) in classified.iter().zip(raw_stmts.iter()).enumerate() {
        if rendered_through.is_some_and(|last| i <= last) {
            continue;
        }
        if let JbStmt::Merge { value } = stmt {
            if ctx.sound_merges.borrow().contains(&(*src as *const Expr as usize)) {
                let overrides = merge_overrides(i, classified, ctx).unwrap_or_default();
                if let Some(last) = overrides.values().copied().max() {
                    sep = emit_merge_with_overrides(value, i, last, &overrides, classified, raw_stmts, ctx, out, sep);
                    rendered_through = Some(last);
                    continue;
                }
                // `json.merge!(record.attributes…)`: the pairs
                // `extract!` writes for the same attributes.
                if let Some((obj, attrs)) = attributes_merge(value, ctx) {
                    sep = emit_pairs(&[JbStmt::Extract { obj, attrs }], &[*src], ctx, out, sep);
                    continue;
                }
            }
        }
        // Synthesis choke point: everything pushed for this DSL
        // statement (key/comma appends, encode_value calls) attributes
        // back to it. The `{` / `}` wrappers belong to the template as
        // a whole and ride the method-level catch-all instead.
        let start = out.len();
        if statement_leaves_block(stmt, src) {
            out.push(refuse_block_exit(src.span));
            continue;
        }
        match (late_of(src, ctx), stmt) {
            (Some(Late::Refused), _) => {
                out.push(refuse_late_value(src.span));
                continue;
            }
            (Some(Late::AfterRest), JbStmt::Pair { key, value }) => {
                let n = ctx.temps.get();
                ctx.temps.set(n + 1);
                let (bind, read) = bind_late_value(value, ctx);
                out.push(bind);
                let cap = format!("__jb_io{n}");
                out.push(assign_accumulator_string_new(&cap));
                // Not into `io` with the value inserted before it: a mark taken in the rest would no longer hold.
                let rest = Ctx { accumulator: cap.clone(), ..ctx.clone() };
                emit_pairs(&classified[i + 1..], &raw_stmts[i + 1..], &rest, out, Sep::After);
                push_separator(out, ctx, sep);
                out.push(io_append_lit(&ctx.accumulator, &format!("\"{}\":", key.as_str())));
                push_pair_value(&read, src, ctx, out);
                let mut rest = var_ref(Symbol::from(cap.as_str()));
                rest.set_hint(Some(IrHint::StringBuilderResult));
                out.push(io_append_call(&ctx.accumulator, rest));
                for e in &mut out[start..] {
                    e.inherit_span(src.span);
                }
                return Sep::After;
            }
            _ => {}
        }
        match stmt {
            JbStmt::Extract { obj, attrs } => {
                let obj_is_arg = obj_is_named_local(obj, &ctx.arg_name);
                let obj_model = record_model_of(obj, ctx);
                let column_model = obj_model.clone().or_else(|| item_model_of(obj, ctx));
                let bound;
                let obj: &Expr = if attrs.len() < 2 || receiver_is_plain(obj, ctx) {
                    obj
                } else {
                    let n = ctx.key_marks.get();
                    ctx.key_marks.set(n + 1);
                    let name = fresh_local(&format!("jb_record{n}"), ctx);
                    out.push(Expr::new(
                        Span::synthetic(),
                        ExprNode::Assign {
                            target: LValue::Var { id: VarId(0), name: name.clone() },
                            value: rewrite_h_escape(&rewrite_route_helpers(obj, ctx)),
                        },
                    ));
                    bound = var_ref(name);
                    &bound
                };
                for attr in attrs {
                    push_separator(out, ctx, sep);
                    out.push(io_append_lit(
                        &ctx.accumulator,
                        &format!("\"{}\":", attr.as_str()),
                    ));
                    out.extend(extract_value(obj, attr, obj_model.as_deref(), column_model.as_deref(), obj_is_arg, src.span, ctx));
                    sep = Sep::After;
                }
            }
            JbStmt::Pair { key, value } => {
                push_separator(out, ctx, sep);
                out.push(io_append_lit(
                    &ctx.accumulator,
                    &format!("\"{}\":", key.as_str()),
                ));
                // `json.created_at message.created_at.utc` — a temporal
                // column of the template's argument, bare or through
                // `utc`/`getutc`/`gmtime`, takes the same
                // `encode_datetime(<col>_raw)` route the Extract arm
                // gives `json.(message, :created_at)`: the stored TEXT
                // is UTC, so `utc` is the identity on it, and
                // `encode_value` would otherwise render `Time#to_s`
                // ("2026-09-12 13:26:25 UTC") where Rails renders
                // `xmlschema(3)` ("2026-09-12T13:26:25.149Z").
                push_pair_value(value, src, ctx, out);
                sep = Sep::After;
            }
            JbStmt::PairPartial { key, partial_path, arg, as_name, locals } => {
                push_separator(out, ctx, sep);
                out.push(io_append_lit(
                    &ctx.accumulator,
                    &format!("\"{}\":", key.as_str()),
                ));
                let arg_ty = ctx.span_types.get(&arg.span);
                let arg = rewrite_h_escape(&rewrite_route_helpers(arg, ctx));
                // Jbuilder's `_set_inline_partial` answers `[]` for a
                // nil value without rendering the partial, whatever
                // the value's static type.
                let (first, arg) = bind_rendered(&arg, locals, ctx);
                out.extend(first);
                let (bound, bound_locals) = bind_partial_locals(locals, as_name, ctx);
                out.extend(bound);
                if matches!(&*arg.node, ExprNode::Lit { value: Literal::Nil }) {
                    out.push(io_append_lit(&ctx.accumulator, "[]"));
                } else {
                    // The value is bound once to a `__val<n>` local unless it
                    // is a plain variable, so the nil check does not
                    // evaluate it twice.
                    let value = match &*arg.node {
                        ExprNode::Var { .. } | ExprNode::Ivar { .. } => arg,
                        _ => {
                            let n = ctx.temps.get();
                            ctx.temps.set(n + 1);
                            let val = fresh_local(&format!("__val{n}"), ctx);
                            out.push(Expr::new(
                                Span::synthetic(),
                                ExprNode::Assign { target: LValue::Var { id: VarId(0), name: val.clone() }, value: arg },
                            ));
                            var_ref(val)
                        }
                    };
                    let render = if arg_ty.is_some_and(is_collection_ty) {
                        // A collection: Jbuilder renders the partial once
                        // per element, into an array.
                        emit_array_partial(&value, partial_path, as_name, &bound_locals, ctx)
                    } else {
                        let mut all = vec![(as_name.clone(), value.clone())];
                        all.extend(bound_locals);
                        emit_partial_call(partial_path, all, ctx)
                    };
                    out.push(Expr::new(
                        Span::synthetic(),
                        ExprNode::If {
                            cond: send(Some(value), "nil?", Vec::new(), None, false),
                            then_branch: io_append_lit(&ctx.accumulator, "[]"),
                            else_branch: seq(render),
                        },
                    ));
                }
                sep = Sep::After;
            }
            JbStmt::Nested { key, body } if conditional_array(body).is_some() => {
                let (cond, then_array, else_array) = conditional_array(body).expect("guarded above");
                let n = ctx.key_marks.get();
                ctx.key_marks.set(n + 1);
                let mark = Symbol::from(format!("{}_key{n}", ctx.accumulator));
                out.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Var { id: VarId(0), name: mark.clone() },
                        value: io_length(ctx),
                    },
                ));
                push_separator(out, ctx, sep);
                out.push(io_append_lit(
                    &ctx.accumulator,
                    &format!("\"{}\":", key.as_str()),
                ));
                // The side with no array sets nothing: an empty object,
                // which `drop_blank_object` takes back with its key.
                let side = |array: Option<&Expr>| match array {
                    Some(stmt) => seq(array_value_appends(stmt, ctx)),
                    None => io_append_lit(&ctx.accumulator, "{}"),
                };
                out.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: cond.clone(),
                        then_branch: side(then_array),
                        else_branch: side(else_array),
                    },
                ));
                out.push(drop_blank_object(mark, ctx));
                sep = if sep == Sep::After { Sep::After } else { Sep::Unknown };
            }
            JbStmt::Nested { key, body } if array_valued_block(body) => {
                let n = ctx.key_marks.get();
                ctx.key_marks.set(n + 1);
                let mark = Symbol::from(format!("{}_key{n}", ctx.accumulator));
                let value_mark = Symbol::from(format!("{}_value{n}", ctx.accumulator));
                let assign = |name: &Symbol| {
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value: io_length(ctx) },
                    )
                };
                out.push(assign(&mark));
                push_separator(out, ctx, sep);
                out.push(io_append_lit(&ctx.accumulator, &format!("\"{}\":", key.as_str())));
                out.push(assign(&value_mark));
                out.extend(array_valued_appends(&flatten_cache_blocks(stmts_of(body)), ctx));
                // No array ran: nothing follows the key, which is taken
                // back with its comma.
                out.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: send(Some(io_length(ctx)), "==", vec![var_ref(value_mark)], None, false),
                        then_branch: send(
                            Some(var_ref(Symbol::from(ctx.accumulator.as_str()))),
                            "slice!",
                            vec![var_ref(mark), io_length(ctx)],
                            None,
                            true,
                        ),
                        else_branch: seq(Vec::new()),
                    },
                ));
                sep = if sep == Sep::After { Sep::After } else { Sep::Unknown };
            }
            JbStmt::Nested { key, body } => {
                let (object, filled) =
                    emit_object_filled(&flatten_cache_blocks(stmts_of(body)), ctx);
                // Jbuilder leaves a key out when its block sets nothing
                // (`_merge_block` answers BLANK, `_set_value` skips it).
                // When the lowerer cannot tell that the block always
                // sets a pair, the key, its comma and its `{}` are
                // taken back at run time.
                let mark = (!filled).then(|| {
                    let n = ctx.key_marks.get();
                    ctx.key_marks.set(n + 1);
                    let mark = Symbol::from(format!("{}_key{n}", ctx.accumulator));
                    out.push(Expr::new(
                        Span::synthetic(),
                        ExprNode::Assign {
                            target: LValue::Var { id: VarId(0), name: mark.clone() },
                            value: io_length(ctx),
                        },
                    ));
                    mark
                });
                push_separator(out, ctx, sep);
                out.push(io_append_lit(
                    &ctx.accumulator,
                    &format!("\"{}\":", key.as_str()),
                ));
                out.extend(object);
                sep = match mark {
                    None => Sep::After,
                    Some(mark) => {
                        out.push(drop_blank_object(mark, ctx));
                        if sep == Sep::After { Sep::After } else { Sep::Unknown }
                    }
                };
            }
            JbStmt::PairBlock { key, collection, item_var, body } => {
                push_separator(out, ctx, sep);
                out.push(io_append_lit(
                    &ctx.accumulator,
                    &format!("\"{}\":", key.as_str()),
                ));
                out.extend(emit_array_block(collection, item_var, body, ctx));
                sep = Sep::After;
            }
            // `json.partial!` next to pairs, or under a condition: the
            // partial renders into the same object, so its pairs join
            // this one's.
            JbStmt::Partial { partial_path, locals } => {
                let locals = locals
                    .iter()
                    .map(|(k, v)| (k.clone(), rewrite_h_escape(&rewrite_route_helpers(v, ctx))))
                    .collect();
                sep = emit_merged_partial(partial_call(partial_path, locals, ctx), ctx, out, sep);
            }
            JbStmt::PartialRecord { arg, as_name, locals, evals } => {
                match record_partial_resolve(arg, as_name.as_ref(), locals, ctx) {
                    Ok(branches) => {
                        let evals: Vec<(Symbol, &Expr)> = evals.iter().map(|(k, v)| (k.clone(), *v)).collect();
                        let (stmts, call) = record_partial_call(arg, &branches, &evals, ctx);
                        out.extend(stmts);
                        sep = emit_merged_partial(call, ctx, out, sep);
                    }
                    // Refused visibly: rendering nothing here was a 200
                    // with the record's keys missing.
                    Err(why) => {
                        crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                            file: String::new(),
                            message: format!("jbuilder: `json.partial!` of a record whose partial is not statically known: {}", why.detail()),
                        });
                        out.push(unsupported_stmt(src.span, "jbuilder partial! of a record", &why.detail()));
                    }
                }
            }
            JbStmt::PartialDynamic { path, locals, dyn_locals } => {
                let prepare = |v: &Expr| rewrite_h_escape(&rewrite_route_helpers(v, ctx));
                let locals: Vec<(Symbol, Expr)> = locals.iter().map(|(k, v)| (k.clone(), prepare(v))).collect();
                let dyn_locals: Vec<(Expr, Expr)> = dyn_locals.iter().map(|(k, v)| (prepare(k), prepare(v))).collect();
                match dynamic_partial_call(path, &locals, &dyn_locals, prepare, ctx) {
                    Some((stmts, call)) => {
                        out.extend(stmts);
                        sep = emit_merged_partial(call, ctx, out, sep);
                    }
                    // No jbuilder partial of the app matches the path's
                    // fixed text: every render raises in Rails, and the
                    // call is refused rather than rendered as nothing.
                    None => {
                        crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                            file: String::new(),
                            message: "jbuilder: `json.partial!` with a path built at run time that names none of the app's jbuilder partials"
                                .to_string(),
                        });
                        out.push(unsupported_stmt(
                            src.span,
                            "jbuilder partial! with a path built at run time",
                            "no jbuilder partial of the app matches the path's fixed text around its interpolation",
                        ));
                    }
                }
            }
            JbStmt::ArrayPartial { .. } | JbStmt::ArrayBlock { .. } | JbStmt::ArrayExtract { .. } => {
                // An array is not merged into an object (jbuilder raises
                // a MergeError once the object has a pair): drop a
                // marker rather than emit malformed JSON.
                out.push(io_append_lit(&ctx.accumulator, ""));
            }
            JbStmt::Cond { cond, then_branch, else_branch } => {
                let branch = |body: &Expr| {
                    let stmts = branch_stmts(body);
                    let classified: Vec<JbStmt<'_>> = stmts.iter().map(|s| classify(s)).collect();
                    let mut appends = Vec::new();
                    let after = emit_pairs(&classified, &stmts, ctx, &mut appends, sep);
                    (seq(appends), after)
                };
                let (then_appends, then_sep) = branch(then_branch);
                let (else_appends, else_sep) = branch(else_branch);
                let is_empty = |e: &Expr| matches!(&*e.node, ExprNode::Seq { exprs } if exprs.is_empty());
                // `x if c` keeps its `if`; `x unless c` ingests as an
                // `if c` with an empty then-branch, which reads better
                // as `if !c`.
                let (cond, then_appends, else_appends) =
                    if is_empty(&then_appends) && !is_empty(&else_appends) {
                        let negated = send(Some((*cond).clone()), "!", Vec::new(), None, false);
                        (negated, else_appends, then_appends)
                    } else {
                        ((*cond).clone(), then_appends, else_appends)
                    };
                out.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::If { cond, then_branch: then_appends, else_branch: else_appends },
                ));
                sep = if then_sep == else_sep { then_sep } else { Sep::Unknown };
            }
            JbStmt::Guarded { body, rescues } => {
                sep = emit_guarded(body, rescues, ctx, out, sep);
            }
            JbStmt::Local => {
                out.push(emit_local(src, ctx));
            }
            JbStmt::Around { call, body } => {
                // The block may run any number of times: its first pair
                // takes a comma unless one is already known, and so
                // does the pair after the call.
                let start = if sep == Sep::After { Sep::After } else { Sep::Unknown };
                let stmts = branch_stmts(body);
                let classified: Vec<JbStmt<'_>> = stmts.iter().map(|s| classify(s)).collect();
                let mut appends = Vec::new();
                emit_pairs(&classified, &stmts, ctx, &mut appends, start);
                let mut call = (*call).clone();
                if let ExprNode::Send { block: Some(block), .. } = &mut *call.node {
                    if let ExprNode::Lambda { body, .. } = &mut *block.node {
                        *body = seq(appends);
                    }
                }
                out.push(call);
                sep = start;
            }
            JbStmt::AroundUnlowered => {
                crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                    file: String::new(),
                    message: "jbuilder: a block on a non-json call reaches `json` but cannot be lowered"
                        .to_string(),
                });
                out.push(unsupported_stmt(
                    src.span,
                    "jbuilder block on a non-json call",
                    "the block reaches `json` but its parameters or form cannot be lowered",
                ));
            }
            JbStmt::ExtractDynamic { obj: Some(obj), args, src: stmt }
                if ctx.dynamic_extracts.borrow().contains_key(&(*stmt as *const Expr as usize)) =>
            {
                let info = ctx.dynamic_extracts.borrow()[&(*stmt as *const Expr as usize)].clone();
                sep = emit_dynamic_extract(obj, args, &info, src.span, ctx, out, sep);
            }
            JbStmt::ExtractDynamic { .. } => {
                crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                    file: String::new(),
                    message: "jbuilder: `json.extract!`, `json.call` or `json.array!` with an attribute list that is not all literal names"
                        .to_string(),
                });
                out.push(unsupported_stmt(
                    src.span,
                    "jbuilder extract! with dynamic attributes",
                    "only literal attribute names are lowered; a splat, a param, an ivar or a constant names keys known only at run time",
                ));
            }
            JbStmt::ArrayHashArgument => {
                crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                    file: String::new(),
                    message: "jbuilder: `json.array!` with a Hash argument that is not `partial:` and `as:` options"
                        .to_string(),
                });
                out.push(unsupported_stmt(
                    src.span,
                    "jbuilder array! with a Hash that is not partial options",
                    "Jbuilder takes the Hash for an attribute name and raises TypeError; only `partial:` with `as:` is an option",
                ));
            }
            JbStmt::Merge { value } if merge_lowers(src, value, ctx) => {
                sep = emit_merge(value, ctx, out, sep);
            }
            JbStmt::Merge { value } if ctx.checked_merges.borrow().contains_key(&(*src as *const Expr as usize)) => {
                let taken = ctx.checked_merges.borrow()[&(*src as *const Expr as usize)].clone();
                sep = emit_checked_merge(value, &taken, ctx, out, sep);
            }
            JbStmt::Merge { .. } => {
                crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                    file: String::new(),
                    message: "jbuilder: `json.merge!` of a value that is not a Hash, or over a key the object may already set"
                        .to_string(),
                });
                out.push(unsupported_stmt(
                    src.span,
                    "jbuilder merge!",
                    "only a Hash literal whose keys the object sets nowhere else (or only in a later pair, with plain pairs between), or a value checked when the template runs in an object whose other keys are all known, is lowered",
                ));
            }
            // A `json.<key>(…)` the classifier does not recognise. Writing
            // it as nothing dropped the key and never evaluated its
            // arguments, with no report: Jbuilder renders it or raises.
            // It is refused where it stands instead, as `ExtractDynamic`
            // is. A statement on any other receiver keeps the empty
            // append.
            JbStmt::Unknown if is_json_send(src) => {
                crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
                    file: String::new(),
                    message: "jbuilder: a `json.<key>(…)` or `json.set!` call whose arguments or block the lowering does not recognise"
                        .to_string(),
                });
                out.push(unsupported_stmt(
                    src.span,
                    "jbuilder call with unrecognised arguments",
                    "the key, its arguments or its block do not match a lowered shape (options that are not literals or that are only known at run time, a non-literal `set!` key, a block that names its own builder)",
                ));
            }
            JbStmt::Unknown if !mentions_json(src) => {
                out.push(rewrite_h_escape(&rewrite_route_helpers(src, ctx)));
            }
            JbStmt::Unknown => {
                out.push(io_append_lit(&ctx.accumulator, ""));
            }
        }
        for e in &mut out[start..] {
            e.inherit_span(src.span);
        }
    }
    sep
}

/// The appends that write the value `json.extract!(obj, attr)` writes
/// under its key: an association's record (or records) as `as_json`
/// writes them, a temporal column of the record's model from its
/// stored text, anything else through `encode_value`.
fn extract_value(
    obj: &Expr,
    attr: &Symbol,
    obj_model: Option<&str>,
    column_model: Option<&str>,
    obj_is_arg: bool,
    span: Span,
    ctx: &Ctx,
) -> Vec<Expr> {
    if let Some(record) = obj_model.and_then(|m| ctx.record_shapes.reader(m, attr)) {
        let read = send(Some(obj.clone()), attr.as_str(), Vec::new(), None, false);
        return record_value_or_refusal(read, record.as_ref(), span, ctx);
    }
    // A temporal column serializes from its `<col>_raw` storage reader
    // (the stored ISO-8601 text), NOT the parsing `<col>` reader. Other
    // columns (Integer, String, …) ride encode_value's type dispatch.
    let encoded = ctx
        .arg_columns
        .get(attr)
        .filter(|_| obj_is_arg)
        .or_else(|| {
            // Not where the model defines the reader itself: `<col>_raw` would skip it.
            let model = column_model.filter(|m| !ctx.record_shapes.defines(m, attr))?;
            ctx.model_columns.get(model)?.get(attr)
        })
        .and_then(|t| temporal_column_json(obj, attr, t))
        .unwrap_or_else(|| json_builder_encode(send(Some(obj.clone()), attr.as_str(), Vec::new(), None, false)));
    vec![io_append_call(&ctx.accumulator, encoded)]
}

fn receiver_is_plain(obj: &Expr, ctx: &Ctx) -> bool {
    match &*obj.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            obj_is_named_local(obj, &ctx.arg_name)
                || ctx
                    .partial_key
                    .as_ref()
                    .and_then(|k| ctx.partials.params.get(k))
                    .is_some_and(|params| params.iter().any(|p| p.as_str() == crate::naming::safe_local(method.as_str())))
        }
        _ => value_is_plain_read(obj),
    }
}

/// What a lowered `json.extract!` with run-time names may write
/// (`mark_dynamic_extracts`).
#[derive(Clone, Debug)]
struct DynamicExtract {
    /// The record's model.
    model: String,
    /// The names a run-time name is dispatched over: the model's
    /// columns and association readers.
    names: Vec<Symbol>,
    /// The model's other public methods, which Rails reads but the
    /// switch does not: such a name is refused when it is reached.
    undispatched: Vec<Symbol>,
    /// Keys another statement of the object may set. Jbuilder keeps one
    /// pair per key, so a run-time name among them would be written
    /// twice by the lowering: refused when the template runs.
    taken: Vec<String>,
    /// Keys an earlier `extract!` of the same record has written:
    /// Jbuilder sets the same value at the same place again, so a
    /// run-time name among them writes nothing.
    written: Vec<String>,
}

/// One argument of `extract!` after the record.
enum ExtractArg<'a> {
    /// A Symbol or String literal name.
    Name(Symbol),
    /// A name known at run time.
    One(&'a Expr),
    /// `*names`: each element a name.
    Splat(&'a Expr),
}

/// The arguments of a `json.extract!` with run-time names, or None when
/// one cannot be a name (a Hash, a literal that is not a plain method
/// name).
fn extract_args(args: &[Expr]) -> Option<Vec<ExtractArg<'_>>> {
    let mut named: Vec<Symbol> = Vec::new();
    let args: Option<Vec<ExtractArg<'_>>> = args
        .iter()
        .map(|a| match &*a.node {
            // `*@one` over a lone name passes that name.
            ExprNode::Splat { value } if matches!(value.ty, Some(crate::ty::Ty::Sym | crate::ty::Ty::Str)) => Some(ExtractArg::One(value)),
            ExprNode::Splat { value } => Some(ExtractArg::Splat(value)),
            ExprNode::Lit { .. } => literal_attribute_names(std::slice::from_ref(a)).map(|mut n| ExtractArg::Name(n.remove(0))),
            ExprNode::Hash { .. } | ExprNode::Array { .. } => None,
            _ => Some(ExtractArg::One(a)),
        })
        .collect();
    // A literal name given twice is one pair, where it was first.
    args.map(|args| {
        args.into_iter()
            .filter(|a| match a {
                ExtractArg::Name(n) if named.contains(n) => false,
                ExtractArg::Name(n) => {
                    named.push(n.clone());
                    true
                }
                _ => true,
            })
            .collect()
    })
}

/// Whether a value of type `ty` may be one Symbol or String rather than a list of them.
fn may_be_lone_name(ty: Option<&crate::ty::Ty>) -> bool {
    use crate::ty::Ty;
    match ty {
        None | Some(Ty::Untyped | Ty::Var { .. } | Ty::Sym | Ty::Str) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| may_be_lone_name(Some(v))),
        _ => false,
    }
}

/// The literal names among `extract!`'s arguments.
fn literal_names_of(args: &[Expr]) -> Vec<Symbol> {
    extract_args(args)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| match a {
            ExtractArg::Name(n) => Some(n),
            _ => None,
        })
        .collect()
}

/// Whether `stmt` may give `obj` (a plain read) another value or
/// change the record it holds: an assignment to it, or a writer or bang
/// method called on it. Any `Assign` to the same name, anywhere in the
/// statement, counts.
fn may_change(stmt: &Expr, obj: &Expr) -> bool {
    let mut found = false;
    fn walk(e: &Expr, obj: &Expr, found: &mut bool) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, .. } => {
                if matches!(&*obj.node, ExprNode::Var { name: n, .. } if n == name) {
                    *found = true;
                }
            }
            ExprNode::Assign { target: LValue::Ivar { name }, .. } => {
                if matches!(&*obj.node, ExprNode::Ivar { name: n } if n == name) {
                    *found = true;
                }
            }
            ExprNode::Send { recv: Some(recv), method, .. } => {
                let m = method.as_str();
                let writes = (m.ends_with('=') && !matches!(m, "==" | "!=" | "<=" | ">=" | "===")) || (m.ends_with('!') && m != "!");
                if writes && same_plain_read(recv, obj) {
                    *found = true;
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, obj, found));
    }
    walk(stmt, obj, &mut found);
    found
}

/// Whether two receivers are the same plain read (a local, an ivar,
/// `self`), so reading one attribute of each gives one value.
fn same_plain_read(a: &Expr, b: &Expr) -> bool {
    match (&*a.node, &*b.node) {
        (ExprNode::Var { name: x, .. }, ExprNode::Var { name: y, .. }) => x == y,
        (ExprNode::Ivar { name: x }, ExprNode::Ivar { name: y }) => x == y,
        (ExprNode::SelfRef, ExprNode::SelfRef) => true,
        _ => false,
    }
}

/// The `json.extract!` statements with run-time names in an object's
/// statement, itself or under its conditions, with the index path that
/// reaches it.
fn dynamic_extract_sites<'a>(stmt: &'a Expr, out: &mut Vec<&'a Expr>) {
    match classify(stmt) {
        JbStmt::ExtractDynamic { src, .. } => out.push(src),
        JbStmt::Cond { then_branch, else_branch, .. } => {
            for s in branch_stmts(then_branch).into_iter().chain(branch_stmts(else_branch)) {
                dynamic_extract_sites(s, out);
            }
        }
        _ => {}
    }
}

/// The keys every run of `stmt` may set, leaving out the statement at
/// `skip`, which sits in it under its conditions. None when one is not
/// known (`object_keys`).
fn keys_without(stmt: &Expr, skip: *const Expr, ctx: &Ctx) -> Option<Vec<String>> {
    if std::ptr::eq(stmt, skip) {
        return Some(Vec::new());
    }
    match classify(stmt) {
        JbStmt::Cond { then_branch, else_branch, .. } => {
            let mut keys = Vec::new();
            for s in branch_stmts(then_branch).into_iter().chain(branch_stmts(else_branch)) {
                keys.extend(keys_without(s, skip, ctx)?);
            }
            Some(keys)
        }
        other => object_keys(&other, ctx),
    }
}

/// Record which `json.extract!` statements with run-time names an
/// object lets be lowered (`Ctx::dynamic_extracts`): the only one in
/// the object, top-level or under conditions, on a record of a model
/// whose columns are its attributes, with every argument a name, and
/// every other statement's keys known. The keys an earlier `extract!`
/// of the same record writes are kept apart (`DynamicExtract::written`).
fn mark_dynamic_extracts(classified: &[JbStmt<'_>], raw_stmts: &[&Expr], ctx: &Ctx) {
    let mut sites: Vec<(usize, &Expr)> = Vec::new();
    for (i, stmt) in raw_stmts.iter().enumerate() {
        let mut found = Vec::new();
        dynamic_extract_sites(stmt, &mut found);
        sites.extend(found.into_iter().map(|s| (i, s)));
    }
    let [(i, site)] = sites.as_slice() else { return };
    let JbStmt::ExtractDynamic { obj: Some(obj), args, .. } = classify(site) else { return };
    if extract_args(args).is_none() {
        return;
    }
    let Some(model) = record_model_of(obj, ctx) else { return };
    let Some((names, undispatched)) = ctx.record_shapes.extract_names(&model) else { return };
    let (mut taken, mut written) = (Vec::new(), Vec::new());
    for (j, stmt) in classified.iter().enumerate() {
        if j == *i {
            continue;
        }
        let keys = match stmt {
            // Only while nothing between the two reassigns or changes
            // the record: then a second read is the same value.
            JbStmt::Extract { obj: other, attrs }
                if j < *i
                    && same_plain_read(other, obj)
                    && !raw_stmts[j + 1..=*i].iter().any(|s| may_change(s, obj)) =>
            {
                written.extend(attrs.iter().map(|a| a.as_str().to_string()));
                continue;
            }
            _ => object_keys(stmt, ctx),
        };
        let Some(keys) = keys else { return };
        taken.extend(keys);
    }
    let Some(around) = keys_without(raw_stmts[*i], *site as *const Expr, ctx) else { return };
    taken.extend(around);
    // A literal name of the call is always written: one that another
    // statement sets, or an earlier `extract!` wrote, would be a second
    // pair. Refused, as a literal-only call over a set key is not.
    let literals = literal_names_of(args);
    if literals.iter().any(|l| taken.iter().chain(&written).any(|k| k == l.as_str())) {
        return;
    }
    // Only a name the record answers can reach a pair: any other raises
    // before it, as in Rails.
    let answers = |k: &String| names.iter().chain(&undispatched).any(|n| n.as_str() == k);
    taken.retain(|k| answers(k));
    taken.sort();
    taken.dedup();
    written.retain(|k| answers(k) && !taken.contains(k));
    written.sort();
    written.dedup();
    ctx.dynamic_extracts
        .borrow_mut()
        .insert(*site as *const Expr as usize, DynamicExtract { model, names, undispatched, taken, written });
}

/// `json.extract!(record, …)` with names known only at run time, as
/// Jbuilder runs it: every argument evaluated first, then one pair per
/// name in order, the value `record.public_send(name)`. A run-time name
/// is dispatched over the model's columns and association readers; a
/// name the record does not answer raises Ruby's `NoMethodError`:
///
///   __jb_name0 = params[:field]
///   __jb_key0 = __jb_name0.to_s
///   if ["id", "name"].include?(__jb_key0)
///     raise "roundhouse: … key \"#{__jb_key0}\" is also set by …"
///   elsif __jb_key0 == "name"
///     io << ","
///     io << "\"name\":"
///     io << JsonBuilder.encode_value(widget.name)
///   elsif …
///   else
///     raise NoMethodError.new("undefined method '#{__jb_key0}' for an instance of Widget")
///   end
///
/// `*names` loops over its elements the same way. A name this call has
/// already written, or an earlier `extract!` of the record
/// (`DynamicExtract::written`), is set again by Jbuilder with the same
/// value in the same place, so it writes nothing.
fn emit_dynamic_extract(
    obj: &Expr,
    args: &[Expr],
    info: &DynamicExtract,
    span: Span,
    ctx: &Ctx,
    out: &mut Vec<Expr>,
    mut sep: Sep,
) -> Sep {
    let args = extract_args(args).expect("checked by mark_dynamic_extracts");
    let obj_is_arg = obj_is_named_local(obj, &ctx.arg_name);
    let n = ctx.key_marks.get();
    ctx.key_marks.set(n + 1);
    let assign = |target: &Symbol, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: target.clone() }, value })
    };
    // The record is evaluated once, before the names, as Ruby evaluates
    // the receiver argument first. A plain read is read where it is used
    // unless a name argument could assign the variable it reads.
    let names_are_plain = args.iter().all(|a| match a {
        ExtractArg::Name(_) => true,
        ExtractArg::One(e) | ExtractArg::Splat(e) => value_is_plain_read(e),
    });
    let bound;
    let obj: &Expr = if matches!(&*obj.node, ExprNode::SelfRef)
        || (names_are_plain && matches!(&*obj.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }))
    {
        obj
    } else {
        let name = fresh_local(&format!("jb_record{n}"), ctx);
        out.push(assign(&name, rewrite_h_escape(&rewrite_route_helpers(obj, ctx))));
        bound = var_ref(name);
        &bound
    };
    let if_else = |cond: Expr, then_branch: Expr, else_branch: Expr| {
        Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch, else_branch })
    };
    let strings = |keys: &[String]| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Array { elements: keys.iter().map(|k| lit_str(k.clone())).collect(), style: Default::default() },
        )
    };
    // Every argument is evaluated before the first pair, as Ruby does.
    let mut values: Vec<Option<Symbol>> = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        values.push(match arg {
            ExtractArg::Name(_) => None,
            ExtractArg::One(e) => {
                let name = fresh_local(&format!("jb_names{n}_{i}"), ctx);
                out.push(assign(&name, rewrite_h_escape(&rewrite_route_helpers(e, ctx))));
                Some(name)
            }
            // `*nil` passes no names.
            ExtractArg::Splat(e) => {
                let name = fresh_local(&format!("jb_names{n}_{i}"), ctx);
                let value = rewrite_h_escape(&rewrite_route_helpers(e, ctx));
                let array = |elements| Expr::new(Span::synthetic(), ExprNode::Array { elements, style: Default::default() });
                // Not `value || []` where the value may be a lone name, which Ruby's splat passes as one.
                let names = if may_be_lone_name(e.ty.as_ref()) {
                    array(vec![Expr::new(Span::synthetic(), ExprNode::Splat { value })])
                } else {
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: value, right: array(Vec::new()) },
                    )
                };
                out.push(assign(&name, names));
                Some(name)
            }
        });
    }
    // The names this call writes, once a run-time one may repeat one.
    let dynamic = args.iter().filter(|a| !matches!(a, ExtractArg::Name(_))).count();
    let tracks = dynamic > 1 || args.iter().any(|a| matches!(a, ExtractArg::Splat(_))) || args.len() > dynamic;
    let seen = fresh_local(&format!("jb_written{n}"), ctx);
    if tracks {
        out.push(assign(&seen, Expr::new(Span::synthetic(), ExprNode::Array { elements: Vec::new(), style: Default::default() })));
    }
    let mut after_dynamic = false;
    for (arg, value) in args.iter().zip(values) {
        match arg {
            ExtractArg::Name(attr) => {
                let mut body = Vec::new();
                push_separator(&mut body, ctx, sep);
                body.push(io_append_lit(&ctx.accumulator, &format!("{}:", json_string_literal(attr.as_str()))));
                body.extend(extract_value(obj, attr, Some(&info.model), Some(&info.model), obj_is_arg, span, ctx));
                if tracks {
                    body.push(send(Some(var_ref(seen.clone())), "<<", vec![lit_str(attr.as_str().to_string())], None, false));
                }
                if after_dynamic {
                    // A run-time name may have written it already.
                    let done = send(Some(var_ref(seen.clone())), "include?", vec![lit_str(attr.as_str().to_string())], None, true);
                    out.push(if_else(done, seq(Vec::new()), seq(body)));
                    sep = if sep == Sep::After { Sep::After } else { Sep::Unknown };
                } else {
                    out.extend(body);
                    sep = Sep::After;
                }
            }
            ExtractArg::One(_) | ExtractArg::Splat(_) => {
                after_dynamic = true;
                let value = value.expect("a run-time name");
                let splat = matches!(arg, ExtractArg::Splat(_));
                let name = if splat { fresh_local(&format!("jb_name{n}"), ctx) } else { value.clone() };
                let key = fresh_local(&format!("jb_key{n}"), ctx);
                let key_ref = || var_ref(key.clone());
                // Already written: by an earlier `extract!` of the record,
                // or by this call.
                let written = |k: Expr| {
                    let earlier = (!info.written.is_empty())
                        .then(|| send(Some(strings(&info.written)), "include?", vec![k.clone()], None, true));
                    let here = tracks.then(|| send(Some(var_ref(seen.clone())), "include?", vec![k], None, true));
                    match (earlier, here) {
                        (Some(a), Some(b)) => Expr::new(
                            Span::synthetic(),
                            ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: a, right: b },
                        ),
                        (Some(a), None) | (None, Some(a)) => a,
                        (None, None) => unreachable!("only asked when a name may be written already"),
                    }
                };
                let may_skip = tracks || !info.written.is_empty();
                let looped = if sep == Sep::After { Sep::After } else { Sep::Unknown };
                let start = if splat { looped } else { sep };
                let model_name = info.model.clone();
                let missing = Expr::new(
                    Span::synthetic(),
                    ExprNode::StringInterp {
                        parts: vec![
                            InterpPart::Text { value: "undefined method '".to_string() },
                            InterpPart::Expr { expr: key_ref() },
                            InterpPart::Text { value: format!("' for an instance of {model_name}") },
                        ],
                    },
                );
                let no_method = crate::lower::controller_to_library::rewrites::typed_exception_const(&["NoMethodError"], Span::synthetic());
                let mut switch = Expr::new(
                    Span::synthetic(),
                    ExprNode::Raise { value: send(Some(no_method), "new", vec![missing], None, true) },
                );
                if !info.undispatched.is_empty() {
                    let names: Vec<String> = info.undispatched.iter().map(|m| m.as_str().to_string()).collect();
                    let message = Expr::new(
                        Span::synthetic(),
                        ExprNode::StringInterp {
                            parts: vec![
                                InterpPart::Text { value: "roundhouse: jbuilder extract! with dynamic attributes not supported: `".to_string() },
                                InterpPart::Expr { expr: key_ref() },
                                InterpPart::Text { value: format!("` is a method of {model_name} that a name known only at run time is not dispatched to") },
                            ],
                        },
                    );
                    switch = if_else(
                        send(Some(strings(&names)), "include?", vec![key_ref()], None, true),
                        send(None, "raise", vec![message], None, true),
                        switch,
                    );
                }
                for attr in info.names.iter().rev() {
                    let mut write = vec![io_append_lit(&ctx.accumulator, &format!("{}:", json_string_literal(attr.as_str())))];
                    write.extend(extract_value(obj, attr, Some(&info.model), Some(&info.model), obj_is_arg, span, ctx));
                    switch = if_else(
                        send(Some(key_ref()), "==", vec![lit_str(attr.as_str().to_string())], None, false),
                        seq(write),
                        switch,
                    );
                }
                let mut write = Vec::new();
                push_separator(&mut write, ctx, start);
                write.push(switch);
                let mut body = if may_skip {
                    vec![if_else(written(key_ref()), seq(Vec::new()), seq(write))]
                } else {
                    write
                };
                if !info.taken.is_empty() {
                    let quoted = json_builder_encode(key_ref());
                    let head = send(Some(lit_str("roundhouse: jbuilder extract! with dynamic attributes not supported: key ".to_string())), "+", vec![quoted], None, false);
                    let message = send(
                        Some(head),
                        "+",
                        vec![lit_str(" is also set by another statement of the object, which Jbuilder merges into one pair".to_string())],
                        None,
                        false,
                    );
                    body = vec![if_else(
                        send(Some(strings(&info.taken)), "include?", vec![key_ref()], None, true),
                        send(None, "raise", vec![message], None, true),
                        seq(body),
                    )];
                }
                body.insert(0, assign(&key, send(Some(var_ref(name.clone())), "to_s", Vec::new(), None, false)));
                if tracks {
                    body.push(send(Some(var_ref(seen.clone())), "<<", vec![key_ref()], None, false));
                }
                if splat {
                    let block = Expr::new(
                        Span::synthetic(),
                        ExprNode::Lambda {
                            extra_params: Vec::new(),
                            params: vec![name.clone()],
                            rest_param: None,
                            block_param: None,
                            block_locals: Vec::new(),
                            body: seq(body),
                            block_style: crate::expr::BlockStyle::Do,
                        },
                    );
                    out.push(send(Some(var_ref(value)), "each", Vec::new(), Some(block), false));
                } else {
                    out.extend(body);
                }
                sep = if splat || may_skip { looped } else { Sep::After };
            }
        }
    }
    sep
}

/// The pairs of a literal `{ kind: "x", "n" => 2 }`: each key as the
/// String Jbuilder writes, with its value. `None` when the value is not
/// a Hash literal or a key is not a Symbol or String literal.
fn literal_merge_pairs(value: &Expr) -> Option<Vec<(String, &Expr)>> {
    let ExprNode::Hash { entries, .. } = &*value.node else { return None };
    entries
        .iter()
        .map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some((value.as_str().to_string(), v)),
            _ => string_literal(k).map(|key| (key, v)),
        })
        .collect()
}

/// `base`, or `base_2`, `base_3`, … when the template already binds or
/// reads that name (`Ctx::bound_names`), so a generated local never
/// overwrites one of the template's, or another generated one: each
/// name handed out is kept (`Ctx::allocated`). Two bases may still
/// meet once suffixed (`jb_local0_label` taken makes it
/// `jb_local0_label_2`, the base for a parameter `label_2`).
fn fresh_local(base: &str, ctx: &Ctx) -> Symbol {
    let mut allocated = ctx.allocated.borrow_mut();
    let name = std::iter::once(base.to_string())
        .chain((2u32..).map(|i| format!("{base}_{i}")))
        .map(Symbol::from)
        .find(|n| !ctx.bound_names.contains(n) && !allocated.contains(n))
        .expect("an unused name");
    allocated.insert(name.clone());
    name
}

/// A sound literal `json.merge!({ … })`: each pair as `json.<key>
/// <value>` writes it. Only reached for a merge `merge_lowers` accepts.
fn emit_merge(value: &Expr, ctx: &Ctx, out: &mut Vec<Expr>, mut sep: Sep) -> Sep {
    for (key, v) in literal_merge_pairs(value).unwrap_or_default() {
        sep = emit_literal_merge_pair(&key, v, ctx, out, sep);
    }
    sep
}

/// `json.merge!(value)` of a value only known when the template runs
/// (an ivar, a method's answer), checked then against Jbuilder 2.15.1's
/// answers before any of its pairs is written:
///
///   merge_hash0 = (@extra)
///   raise "… nil …" if merge_hash0.nil?
///   raise "… not a Hash …" if !(merge_hash0.is_a?(Hash))
///   merge_keys0 = []
///   merge_hash0.each do |merge_key0, merge_value0|
///     merge_name0 = merge_key0.to_s
///     raise "… key " + JsonBuilder.encode_value(merge_name0) + " …" if merge_keys0.include?(merge_name0)
///     raise "… key " + JsonBuilder.encode_value(merge_name0) + " …" if ["id", "name"].include?(merge_name0)
///     merge_keys0 << merge_name0
///   end
///   merge_hash0.each do |merge_key0, merge_value0|
///     io << "," if !(io.end_with?("{"))
///     io << JsonBuilder.encode_value(merge_key0.to_s)
///     io << ":"
///     io << JsonBuilder.encode_value(merge_value0)
///   end
///
/// A Hash with no key the object sets otherwise (`taken`, the other
/// statements' keys) is its pairs in order, and an empty one writes
/// nothing, as Jbuilder writes them. Every other case is an answer a
/// stream of pairs cannot give, so it raises:
/// - nil: Jbuilder makes the whole object `null` (and a later pair
///   raises `NullError`);
/// - anything but a Hash: `MergeError`, or an Array rendered whole when
///   the object is still empty;
/// - a key another statement sets: a String key is deep-merged into an
///   earlier pair or replaced in place by a later one, a Symbol key
///   answers `detected duplicate key`;
/// - two keys of the Hash that render the same (`a:` and `"a"`):
///   `detected duplicate key`.
fn emit_checked_merge(value: &Expr, taken: &[String], ctx: &Ctx, out: &mut Vec<Expr>, sep: Sep) -> Sep {
    let n = ctx.key_marks.get();
    ctx.key_marks.set(n + 1);
    let hash = fresh_local(&format!("merge_hash{n}"), ctx);
    let seen = fresh_local(&format!("merge_keys{n}"), ctx);
    let key_var = fresh_local(&format!("merge_key{n}"), ctx);
    let value_var = fresh_local(&format!("merge_value{n}"), ctx);
    let name = fresh_local(&format!("merge_name{n}"), ctx);
    let assign = |target: &Symbol, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: target.clone() }, value })
    };
    let raise_if = |cond: Expr, message: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond,
                then_branch: send(None, "raise", vec![message], None, true),
                else_branch: seq(Vec::new()),
            },
        )
    };
    let refusal = |why: &str| lit_str(format!("roundhouse: jbuilder merge! not supported: {why}"));
    let key_refusal = |why: &str| {
        let quoted = json_builder_encode(var_ref(name.clone()));
        let head = send(Some(refusal("key ")), "+", vec![quoted], None, false);
        send(Some(head), "+", vec![lit_str(format!(" {why}"))], None, false)
    };
    let each = |params: (Symbol, Symbol), body: Vec<Expr>| {
        let block = Expr::new(
            Span::synthetic(),
            ExprNode::Lambda {
                extra_params: Vec::new(),
                params: vec![params.0, params.1],
                rest_param: None,
                block_param: None,
                block_locals: Vec::new(),
                body: seq(body),
                block_style: crate::expr::BlockStyle::Do,
            },
        );
        send(Some(var_ref(hash.clone())), "each", Vec::new(), Some(block), false)
    };

    out.push(assign(&hash, rewrite_h_escape(&rewrite_route_helpers(value, ctx))));
    out.push(raise_if(
        send(Some(var_ref(hash.clone())), "nil?", Vec::new(), None, false),
        refusal("nil, which Jbuilder renders as a null object"),
    ));
    let is_hash = send(Some(var_ref(hash.clone())), "is_a?", vec![const_path(&[Symbol::from("Hash")])], None, true);
    out.push(raise_if(
        send(Some(is_hash), "!", Vec::new(), None, false),
        refusal("a value that is not a Hash, which Jbuilder raises MergeError for (or renders whole as an empty object's value)"),
    ));

    // Every key first: a refused merge writes none of its pairs.
    out.push(assign(&seen, Expr::new(Span::synthetic(), ExprNode::Array { elements: Vec::new(), style: Default::default() })));
    let mut check = vec![assign(&name, send(Some(var_ref(key_var.clone())), "to_s", Vec::new(), None, false))];
    check.push(raise_if(
        send(Some(var_ref(seen.clone())), "include?", vec![var_ref(name.clone())], None, true),
        key_refusal("appears twice in the merged Hash, which Jbuilder renders as a duplicate key"),
    ));
    if !taken.is_empty() {
        let keys = Expr::new(
            Span::synthetic(),
            ExprNode::Array { elements: taken.iter().map(|k| lit_str(k.clone())).collect(), style: Default::default() },
        );
        check.push(raise_if(
            send(Some(keys), "include?", vec![var_ref(name.clone())], None, true),
            key_refusal("is also set by another statement of the object, which Jbuilder merges into or answers a duplicate key for"),
        ));
    }
    check.push(send(Some(var_ref(seen.clone())), "<<", vec![var_ref(name.clone())], None, false));
    out.push(each((key_var.clone(), value_var.clone()), check));

    let mut body = Vec::new();
    push_separator(&mut body, ctx, if sep == Sep::After { Sep::After } else { Sep::Unknown });
    let key_string = send(Some(var_ref(key_var.clone())), "to_s", Vec::new(), None, false);
    body.push(io_append_call(&ctx.accumulator, json_builder_encode(key_string)));
    body.push(io_append_lit(&ctx.accumulator, ":"));
    body.push(io_append_call(&ctx.accumulator, json_builder_encode(var_ref(value_var.clone()))));
    out.push(each((key_var, value_var), body));
    // The hash may be empty: the next pair asks the accumulator, unless
    // one is already known to be there.
    if sep == Sep::After { Sep::After } else { Sep::Unknown }
}

/// `json.merge!(hash)` with later pairs that replace some of its keys.
///
/// Jbuilder reads the merge, then evaluates each pair in source order,
/// and the object answers the merge's key order with the pair's value:
/// a key cannot be written until the pair that replaces it has run, and
/// the statements before that pair must run ahead of it. So the merged
/// keys ahead of the first replaced one are written as usual, the rest
/// of the merge is rendered into a local of its own, as is each pair
/// through the last replacing one in source order, and only then is
/// everything appended in the object's order:
///
///   io << "\"name\":"
///   io << JsonBuilder.encode_value(widget.name)
///   __jb_io0 = String.new
///   __jb_io0 << "\"kind\":"
///   __jb_io0 << JsonBuilder.encode_value(widget.kind)
///   __jb_io1 = String.new
///   __jb_io1 << "\"label\":"
///   __jb_io1 << JsonBuilder.encode_value(widget.label)
///   __jb_io2 = String.new
///   __jb_io2 << "\"price\":"
///   __jb_io2 << JsonBuilder.encode_value(widget.list_price)
///   io << ","
///   io << __jb_io2
///   io << ","
///   io << __jb_io0
///   io << ","
///   io << __jb_io1
///
/// Each local holds rendered pairs, the same capture `json.cache!` takes,
/// so every form a pair's value lowers to works unchanged.
#[allow(clippy::too_many_arguments)]
fn emit_merge_with_overrides(
    value: &Expr,
    i: usize,
    last: usize,
    overrides: &crate::det::HashMap<String, usize>,
    classified: &[JbStmt<'_>],
    raw_stmts: &[&Expr],
    ctx: &Ctx,
    out: &mut Vec<Expr>,
    mut sep: Sep,
) -> Sep {
    let start = out.len();
    let src = raw_stmts[i];
    let own = merge_own_keys(value, ctx).unwrap_or_default();
    // The keys given, as the merge writes them.
    let merged = |keys: &[String], ctx: &Ctx, out: &mut Vec<Expr>, mut sep: Sep| -> Sep {
        if let Some((obj, _)) = attributes_merge(value, ctx) {
            let attrs = keys.iter().map(|k| Symbol::from(k.as_str())).collect();
            return emit_pairs(&[JbStmt::Extract { obj, attrs }], &[src], ctx, out, sep);
        }
        let pairs = literal_merge_pairs(value).unwrap_or_default();
        for key in keys {
            if let Some((key, v)) = pairs.iter().find(|(k, _)| k == key) {
                sep = emit_literal_merge_pair(key, v, ctx, out, sep);
            }
        }
        sep
    };
    // Render into a fresh local: the text of its pairs, with no comma
    // before the first, for `append` to place.
    let capture = |out: &mut Vec<Expr>, render: &dyn Fn(&Ctx, &mut Vec<Expr>)| -> String {
        let n = ctx.temps.get();
        ctx.temps.set(n + 1);
        let cap = format!("__jb_io{n}");
        out.push(assign_accumulator_string_new(&cap));
        render(&Ctx { accumulator: cap.clone(), ..ctx.clone() }, out);
        cap
    };
    let append = |cap: &str, out: &mut Vec<Expr>, sep: Sep| -> Sep {
        push_separator(out, ctx, sep);
        let mut read = var_ref(Symbol::from(cap));
        read.set_hint(Some(IrHint::StringBuilderResult));
        out.push(io_append_call(&ctx.accumulator, read));
        Sep::After
    };

    let first = own.iter().position(|k| overrides.contains_key(k)).unwrap_or(own.len());
    if first > 0 {
        sep = merged(&own[..first], ctx, out, sep);
    }
    // What is left of the merge is read before any pair runs.
    enum Slot {
        Captured(String),
        Replaced(usize),
    }
    let mut slots: Vec<Slot> = Vec::new();
    let mut run: Vec<String> = Vec::new();
    let flush = |run: &mut Vec<String>, slots: &mut Vec<Slot>, out: &mut Vec<Expr>| {
        if !run.is_empty() {
            let keys = std::mem::take(run);
            slots.push(Slot::Captured(capture(out, &|c, o| {
                merged(&keys, c, o, Sep::First);
            })));
        }
    };
    for key in &own[first..] {
        match overrides.get(key) {
            Some(&j) => {
                flush(&mut run, &mut slots, out);
                slots.push(Slot::Replaced(j));
            }
            None => run.push(key.clone()),
        }
    }
    flush(&mut run, &mut slots, out);
    // Each pair through the last replacing one, in source order.
    let captures: Vec<(usize, String)> = (i + 1..=last)
        .map(|j| {
            let cap = capture(out, &|c, o| {
                emit_pairs(std::slice::from_ref(&classified[j]), &[raw_stmts[j]], c, o, Sep::First);
            });
            (j, cap)
        })
        .collect();
    let of = |j: usize| captures.iter().find(|(at, _)| *at == j).map(|(_, cap)| cap.as_str()).unwrap_or("");
    for slot in &slots {
        sep = match slot {
            Slot::Captured(cap) => append(cap, out, sep),
            Slot::Replaced(j) => append(of(*j), out, sep),
        };
    }
    for (j, cap) in &captures {
        if !overrides.values().any(|at| at == j) {
            sep = append(cap, out, sep);
        }
    }
    for e in &mut out[start..] {
        e.inherit_span(src.span);
    }
    sep
}

/// One pair of a literal `json.merge!`, as `json.<key> <value>` writes it.
fn emit_literal_merge_pair(key: &str, value: &Expr, ctx: &Ctx, out: &mut Vec<Expr>, sep: Sep) -> Sep {
    push_separator(out, ctx, sep);
    out.push(io_append_lit(&ctx.accumulator, &format!("{}:", json_string_literal(key))));
    let encoded = json_builder_encode(rewrite_h_escape(&rewrite_route_helpers(value, ctx)));
    out.push(io_append_call(&ctx.accumulator, encoded));
    Sep::After
}

/// `json.merge!(record.attributes)`, narrowed by any chain of
/// `except(...)` / `slice(...)` with literal keys: the record and the
/// attributes the merge writes, in the order Rails' Hash answers them.
/// `attributes` is the record's columns under String keys, in column
/// order (an enum column under its label), so the merge is the object
/// `json.extract!(record, *those)` builds. Only for the template's own
/// record, whose model's columns are known (`Ctx::arg_attributes`).
///
/// The Hash is String-keyed: a Symbol passed to `except` / `slice`
/// names no key, as on Rails' plain Hash. `slice` answers in its
/// arguments' order.
fn attributes_merge<'a>(value: &'a Expr, ctx: &Ctx) -> Option<(&'a Expr, Vec<Symbol>)> {
    let mut ops: Vec<(bool, Vec<Option<String>>)> = Vec::new();
    let mut cur = value;
    let record = loop {
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*cur.node else { return None };
        match method.as_str() {
            "except" | "slice" => {
                let keys = args
                    .iter()
                    .map(|a| match &*a.node {
                        ExprNode::Lit { value: Literal::Sym { .. } } => Some(None),
                        _ => string_literal(a).map(Some),
                    })
                    .collect::<Option<Vec<_>>>()?;
                ops.push((method.as_str() == "slice", keys));
                cur = recv;
            }
            "attributes" if args.is_empty() => break recv,
            _ => return None,
        }
    };
    if !obj_is_named_local(record, &ctx.arg_name) {
        return None;
    }
    let mut keys: Vec<String> = ctx.arg_attributes.clone()?;
    for (slice, names) in ops.into_iter().rev() {
        let names: Vec<String> = names.into_iter().flatten().collect();
        keys = if slice {
            let mut picked: Vec<String> = Vec::new();
            for n in names {
                if keys.contains(&n) && !picked.contains(&n) {
                    picked.push(n);
                }
            }
            picked
        } else {
            keys.into_iter().filter(|k| !names.contains(k)).collect()
        };
    }
    Some((record, keys.into_iter().map(Symbol::from).collect()))
}

/// Whether a literal `json.merge!` statement is written at compile
/// time: a literal Hash its object proved sound (`mark_sound_merges`).
/// Any other value is checked when the template runs
/// (`Ctx::checked_merges`) or refused.
fn merge_lowers(stmt: &Expr, value: &Expr, ctx: &Ctx) -> bool {
    literal_merge_pairs(value).is_some() && ctx.sound_merges.borrow().contains(&(stmt as *const Expr as usize))
}

/// The keys the other statements of the object may set, when the merge
/// at `i` is checked when the template runs: a value that is not a
/// literal (a literal Hash's keys are known, an Array literal is never
/// pairs), not a splat (whose elements are the arguments), not a chain
/// over `attributes` (whose keys the lowering only trusts as
/// `attributes_merge` reads them), and every other statement's
/// keys known. `None` keeps the merge refused.
fn checked_merge_keys(i: usize, classified: &[JbStmt<'_>], ctx: &Ctx) -> Option<Vec<String>> {
    let JbStmt::Merge { value } = &classified[i] else { return None };
    // A splat (`json.merge!(*args)`) passes its elements as the
    // arguments: binding it as one value would make it an Array.
    if matches!(&*value.node, ExprNode::Array { .. } | ExprNode::Splat { .. })
        || literal_merge_pairs(value).is_some()
        || reads_attributes(value)
    {
        return None;
    }
    let mut keys: Vec<String> = Vec::new();
    for (j, stmt) in classified.iter().enumerate() {
        if j == i {
            continue;
        }
        for key in object_keys(stmt, ctx)? {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    Some(keys)
}

/// `record.attributes`, narrowed by `except` / `slice` or not.
fn reads_attributes(value: &Expr) -> bool {
    match &*value.node {
        ExprNode::Send { recv: Some(recv), method, block: None, .. } => match method.as_str() {
            "attributes" => true,
            "except" | "slice" => reads_attributes(recv),
            _ => false,
        },
        _ => false,
    }
}

/// The keys every run of `stmt` may set in its object, when they are
/// all known: a pair's key, `extract!`'s attributes, a literal merge's
/// keys, both branches of a condition. `None` for a partial, a block
/// on another call, a merge of a non-literal, or anything unknown.
fn object_keys(stmt: &JbStmt<'_>, ctx: &Ctx) -> Option<Vec<String>> {
    let branch = |body: &Expr| -> Option<Vec<String>> {
        let mut keys = Vec::new();
        for s in branch_stmts(body) {
            keys.extend(object_keys(&classify(s), ctx)?);
        }
        Some(keys)
    };
    match stmt {
        JbStmt::Extract { attrs, .. } => Some(attrs.iter().map(|a| a.as_str().to_string()).collect()),
        JbStmt::Pair { key, .. }
        | JbStmt::PairPartial { key, .. }
        | JbStmt::Nested { key, .. }
        | JbStmt::PairBlock { key, .. } => Some(vec![key.as_str().to_string()]),
        JbStmt::Merge { value } => match literal_merge_pairs(value) {
            Some(pairs) => Some(pairs.into_iter().map(|(k, _)| k).collect()),
            None => attributes_merge(value, ctx).map(|(_, attrs)| attrs.iter().map(|a| a.as_str().to_string()).collect()),
        },
        // Refused: the statement lowers to a raise, so a run that
        // reaches it renders nothing and sets no key in this object.
        JbStmt::Local => Some(Vec::new()),
        // Lowered: its literal names, and every name the run-time ones
        // are dispatched over. Refused otherwise, as above.
        JbStmt::ExtractDynamic { args, src, .. } => {
            let mut keys: Vec<String> = Vec::new();
            if let Some(info) = ctx.dynamic_extracts.borrow().get(&(*src as *const Expr as usize)) {
                keys.extend(literal_names_of(args).into_iter().map(|a| a.as_str().to_string()));
                // A run-time name another statement sets is refused, and
                // one an earlier `extract!` wrote is not written again:
                // neither is a key this statement adds.
                keys.extend(
                    info.names
                        .iter()
                        .map(|a| a.as_str().to_string())
                        .filter(|k| !info.taken.contains(k) && !info.written.contains(k)),
                );
            }
            Some(keys)
        }
        JbStmt::Cond { then_branch, else_branch, .. } => {
            let mut keys = branch(then_branch)?;
            keys.extend(branch(else_branch)?);
            Some(keys)
        }
        _ => None,
    }
}

/// The keys a `json.merge!` writes, when they are statically known: a
/// literal Hash's, or the columns of the template's record.
fn merge_own_keys(value: &Expr, ctx: &Ctx) -> Option<Vec<String>> {
    match literal_merge_pairs(value) {
        Some(pairs) => Some(pairs.into_iter().map(|(k, _)| k).collect()),
        None => attributes_merge(value, ctx).map(|(_, attrs)| attrs.iter().map(|a| a.as_str().to_string()).collect()),
    }
}

/// Whether a merged value can go unevaluated: a later pair replaces it,
/// so the lowering never writes it. Only a literal or a plain read,
/// where Jbuilder's evaluating it first shows nothing.
fn value_is_plain_read(value: &Expr) -> bool {
    match &*value.node {
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } | ExprNode::SelfRef => true,
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| value_is_plain_read(k) && value_is_plain_read(v)),
        ExprNode::Array { elements, .. } => elements.iter().all(value_is_plain_read),
        _ => false,
    }
}

/// Whether `key` of this merge may be replaced by a later pair. An
/// attribute is always a String key whose read shows nothing. In a
/// literal, a String key with a plain value: a Symbol key stays beside
/// the pair's String key in Jbuilder's Hash, and rendering that raises
/// `JSON::GeneratorError` (duplicate key).
fn merged_key_is_replaceable(value: &Expr, key: &str) -> bool {
    let ExprNode::Hash { entries, .. } = &*value.node else { return true };
    entries
        .iter()
        .find(|(k, _)| string_literal(k).as_deref() == Some(key))
        .is_some_and(|(_, v)| value_is_plain_read(v))
}

/// Whether the pair at `j` can replace a key of the merge at `i`: it
/// is a plain pair, and so is every statement between them, which is
/// what `emit_merge_with_overrides` renders in order. A local, a partial,
/// a block or a condition between them stays refused.
fn pair_replaces_merged_key(i: usize, j: usize, classified: &[JbStmt<'_>]) -> bool {
    classified[i + 1..=j].iter().all(|stmt| matches!(stmt, JbStmt::Pair { .. }))
}

/// When the merge at `i` is sound, the later pairs that replace one of
/// its keys, as key to statement index. `None` when it is not sound: its
/// keys are unknown or repeated, another statement's keys are unknown, or
/// one of its keys is set by anything but a single later pair that can be
/// written at the merged key.
///
/// Jbuilder's attributes are a Hash, so `json.<key>` over a merged
/// String key assigns it: the value is the pair's and the position is
/// the merge's. A key set before the merge is deep-merged, or raises for
/// a Symbol key, so it is never a second pair.
fn merge_overrides(i: usize, classified: &[JbStmt<'_>], ctx: &Ctx) -> Option<crate::det::HashMap<String, usize>> {
    let JbStmt::Merge { value } = &classified[i] else { return None };
    let own = merge_own_keys(value, ctx)?;
    let distinct: crate::det::HashSet<&String> = own.iter().collect();
    if distinct.len() != own.len() {
        return None;
    }
    let mut overrides = crate::det::HashMap::default();
    for (j, stmt) in classified.iter().enumerate() {
        if j == i {
            continue;
        }
        for key in object_keys(stmt, ctx)? {
            if !distinct.contains(&key) {
                continue;
            }
            if j < i
                || overrides.contains_key(&key)
                || !merged_key_is_replaceable(value, &key)
                || !pair_replaces_merged_key(i, j, classified)
            {
                return None;
            }
            overrides.insert(key, j);
        }
    }
    Some(overrides)
}

/// Record which of an object's own (top-level) literal `json.merge!`
/// statements are sound (`merge_overrides`).
///
/// A top-level merge of any other value is recorded with the keys the
/// object's other statements may set (`checked_merge_keys`), for the
/// check `emit_checked_merge` makes when the template runs.
fn mark_sound_merges(classified: &[JbStmt<'_>], raw_stmts: &[&Expr], ctx: &Ctx) {
    for (i, stmt) in raw_stmts.iter().enumerate().take(classified.len()) {
        let addr = *stmt as *const Expr as usize;
        if merge_overrides(i, classified, ctx).is_some() {
            ctx.sound_merges.borrow_mut().insert(addr);
        } else if let Some(keys) = checked_merge_keys(i, classified, ctx) {
            ctx.checked_merges.borrow_mut().insert(addr, keys);
        }
    }
}

/// `"key"` as a JSON string literal (quotes and backslashes escaped).
fn json_string_literal(key: &str) -> String {
    serde_json::to_string(key).unwrap_or_else(|_| format!("\"{key}\""))
}

/// `begin … rescue … end` around pairs, with Jbuilder's outcome when
/// the body raises: the pairs it finished stay, and the rescue's pairs
/// follow them.
///
///   io_mark = io.length
///   begin
///     io << "\"id\":"
///     io << JsonBuilder.encode_value(widget.id)
///     io_mark = io.length
///     …
///   rescue StandardError
///     io.slice!(io_mark, io.length)
///     io << "," if !(io.end_with?("{"))
///     io << "\"error\":"
///     …
///   end
///
/// Jbuilder sets a pair only once its value is computed, so a raise
/// inside one leaves nothing of it; here the key (and its comma) is
/// already appended by then, which is what the mark after each finished
/// statement is for. A rescue starts from the comma state of any mark,
/// and the state after the whole statement is that of the body's end or
/// any rescue's end.
fn emit_guarded(
    body: &Expr,
    rescues: &[RescueClause],
    ctx: &Ctx,
    out: &mut Vec<Expr>,
    sep: Sep,
) -> Sep {
    let mark = Symbol::from(format!("{}_mark", ctx.accumulator));
    let length = || {
        send(Some(var_ref(Symbol::from(ctx.accumulator.as_str()))), "length", Vec::new(), None, false)
    };
    let set_mark = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign { target: LValue::Var { id: VarId(0), name: mark.clone() }, value: length() },
        )
    };
    let merge = |a: Sep, b: Sep| if a == b { a } else { Sep::Unknown };

    out.push(set_mark());
    let mut body_out: Vec<Expr> = Vec::new();
    let mut at_mark = sep;
    let mut state = sep;
    for stmt in branch_stmts(body) {
        state = emit_pairs(&[classify(stmt)], &[stmt], ctx, &mut body_out, state);
        body_out.push(set_mark());
        at_mark = merge(at_mark, state);
    }

    let mut after = state;
    let mut clauses: Vec<RescueClause> = Vec::new();
    for clause in rescues {
        let mut appends = vec![send(
            Some(var_ref(Symbol::from(ctx.accumulator.as_str()))),
            "slice!",
            vec![var_ref(mark.clone()), length()],
            None,
            true,
        )];
        let stmts = branch_stmts(&clause.body);
        let classified: Vec<JbStmt<'_>> = stmts.iter().map(|s| classify(s)).collect();
        let end = emit_pairs(&classified, &stmts, ctx, &mut appends, at_mark);
        after = merge(after, end);
        clauses.push(RescueClause {
            classes: clause.classes.clone(),
            binding: clause.binding.clone(),
            body: seq(appends),
        });
    }
    out.push(Expr::new(
        Span::synthetic(),
        ExprNode::BeginRescue {
            body: seq(body_out),
            rescues: clauses,
            else_branch: None,
            ensure: None,
            implicit: false,
        },
    ));
    after
}

/// A template local as written, its value given the rewrites a pair's
/// value gets (`<x>_url` to its absolute URL over `RouteHelpers.<x>_path`,
/// `h`): the value is read by pairs later, and the emitted view has no
/// `_url` helpers.
fn emit_local(stmt: &Expr, ctx: &Ctx) -> Expr {
    if leaves_block(stmt) {
        return refuse_block_exit(stmt.span);
    }
    let ExprNode::Assign { target, value } = &*stmt.node else {
        return stmt.clone();
    };
    let mut out = Expr::new(
        stmt.span,
        ExprNode::Assign {
            target: target.clone(),
            value: rewrite_h_escape(&rewrite_route_helpers(value, ctx)),
        },
    );
    out.ty = stmt.ty.clone();
    out
}

fn classify<'a>(stmt: &'a Expr) -> JbStmt<'a> {
    if let ExprNode::BeginRescue { body, rescues, else_branch: None, ensure: None, .. } = &*stmt.node {
        if !rescues.is_empty() {
            return JbStmt::Guarded { body, rescues };
        }
    }
    if let ExprNode::If { cond, then_branch, else_branch } = &*stmt.node {
        return JbStmt::Cond { cond, then_branch, else_branch };
    }
    if let ExprNode::Assign { target: LValue::Var { .. }, .. } = &*stmt.node {
        return JbStmt::Local;
    }
    if let ExprNode::Send { recv, block: Some(block), .. } = &*stmt.node {
        // A block parameter named `json` shadows the builder: the
        // block's `json.` calls go to whatever the call yields, which
        // the lowering cannot follow.
        let binds_json = matches!(&*block.node, ExprNode::Lambda { params, .. }
            if params.iter().any(|p| p.as_str() == "json"));
        if !recv.as_ref().is_some_and(is_json_receiver) && (binds_json || mentions_json(block)) {
            return match &*block.node {
                ExprNode::Lambda { params, rest_param: None, body, .. }
                    if !params.iter().any(|p| p.as_str() == "json") =>
                {
                    JbStmt::Around { call: stmt, body }
                }
                _ => JbStmt::AroundUnlowered,
            };
        }
    }
    let ExprNode::Send {
        recv: Some(recv),
        method,
        args,
        block,
        ..
    } = &*stmt.node
    else {
        return JbStmt::Unknown;
    };
    if !is_json_receiver(recv) {
        return JbStmt::Unknown;
    }
    match method.as_str() {
        // `json.extract! obj, :a, :b` and its `.()` spelling
        // `json.(obj, :a, :b)`, which prism parses as a `call` Send.
        // Jbuilder documents the two as the same thing and campfire's
        // bot API writes the short one; matching only `extract!` left
        // every template that used it emitting a `"call"` key.
        "call" if args.len() == 1 && item_block(block).is_some() => {
            let Some((item_var, body)) = item_block(block) else { return JbStmt::Unknown };
            JbStmt::ArrayBlock { collection: &args[0], item_var, body }
        }
        "extract!" | "call" => {
            // First arg = object, rest = attribute symbols.
            let Some((obj, rest)) = args.split_first() else {
                return JbStmt::Unknown;
            };
            // Silently writing nothing for this statement is a 200 with
            // keys missing; a list that is not all literal names is
            // refused instead.
            let Some(attrs) = literal_attribute_names(rest) else {
                return JbStmt::ExtractDynamic { obj: Some(obj), args: rest, src: stmt };
            };
            JbStmt::Extract { obj, attrs }
        }
        // `json.merge!(hash)`: Jbuilder merges the hash's pairs into
        // the object being built (`_merge_values`). Without this arm
        // the name fell through to the single-pair shape below and the
        // template wrote a key named `merge!`.
        "merge!" if args.len() == 1 && block.is_none() => JbStmt::Merge { value: &args[0] },
        "array!" => {
            // `json.array! @col, partial: P, as: V`. First positional
            // is the collection; trailing Hash carries partial/as.
            let Some(collection) = args.first() else {
                return JbStmt::Unknown;
            };
            // `json.array! col do |x| … end` — the block builds each
            // element. Only with no options: Jbuilder renders a
            // `partial:` before it looks at a block.
            if args.len() == 1 {
                if let Some((item_var, body)) = item_block(block) {
                    return JbStmt::ArrayBlock { collection, item_var, body };
                }
            }
            // `json.array! col, :a, :b` — no options, attribute names:
            // Jbuilder extracts them from each element
            // (`_map_collection` over `extract!`).
            let rest = &args[1..];
            // JbuilderTemplate#array! reads its FIRST extra argument as
            // options only when it holds both `partial:` and `as:`
            // (`_partial_options?`); any other Hash is an attribute name
            // to `_extract`, which raises. Refused rather than dropped.
            let partial_options = rest.first().and_then(|a| extract_hash(a)).is_some_and(|opts| {
                hash_get_value(opts, "partial").is_some() && hash_get_value(opts, "as").is_some()
            });
            if block.is_none() && !partial_options && rest.iter().any(|a| extract_hash(a).is_some()) {
                return JbStmt::ArrayHashArgument;
            }
            if block.is_none() && !rest.is_empty() && !rest.iter().any(|a| extract_hash(a).is_some()) {
                return match literal_attribute_names(rest) {
                    Some(attrs) => JbStmt::ArrayExtract { collection, attrs },
                    None => JbStmt::ExtractDynamic { obj: None, args: rest, src: stmt },
                };
            }
            let Some(opts) = args.iter().skip(1).find_map(extract_hash) else {
                return JbStmt::Unknown;
            };
            let partial_path = match hash_get_string(&opts, "partial") {
                Some(s) => s,
                None => return JbStmt::Unknown,
            };
            let (Some(item_var), Some(locals)) = (hash_get_name(opts, "as"), inline_partial_locals(opts)) else {
                return JbStmt::Unknown;
            };
            JbStmt::ArrayPartial { collection, partial_path, item_var, locals }
        }
        "partial!" => {
            // `json.partial! partial: P, collection: C, as: V` — the
            // COLLECTION form, which Jbuilder documents as the same
            // thing `array!` does one line up: render each element
            // through the partial, answer a top-level ARRAY. campfire's
            // autocomplete index is spelled this way, and matching only
            // the positional form below left the whole template
            // Unknown — a lowered method whose body emitted `{}` and
            // whose only caller then disagreed with it about arity.
            //
            // Checked BEFORE the positional shape because this call has
            // no positional at all: `args.first()` is the options Hash,
            // and asking it for a string path is what failed.
            if let Some(opts) = args.iter().find_map(extract_hash) {
                if let (Some(partial_path), Some(item_var)) = (
                    hash_get_string(opts, "partial"),
                    hash_get_name(opts, "as"),
                ) {
                    if let Some(collection) = hash_get_value(opts, "collection") {
                        let Some(locals) = inline_partial_locals(opts) else { return JbStmt::Unknown };
                        return JbStmt::ArrayPartial { collection, partial_path, item_var, locals };
                    }
                }
            }
            // `json.partial! P, V: <expr>`. First positional is the
            // partial path; trailing Hash has one entry whose value
            // is the arg to pass.
            let Some(path_arg) = args.first() else {
                return JbStmt::Unknown;
            };
            // `json.partial! @record` — a positional that is a record,
            // not a path. Jbuilder renders the record's own partial
            // (`record.to_partial_path`) with the record as its local.
            // `partial:` and `as:` after it, as literals, do not change
            // that:
            // jbuilder's `partial!` sets `options[:partial]` to the
            // positional, over the option, and `as:` only names the
            // local (`record_partial_path` checks it is the name the
            // lowered partial takes the record under). `cached:` is a
            // rendering option Jbuilder strips from the locals with the
            // other two; for one record it only turns on fragment
            // caching (Action View's collection renderer is the only
            // one that reads it), so it renders the same partial. Ruby
            // evaluates any of the three before the render, so one that
            // is not a literal stays Unknown, as in the keyed form.
            //
            // Every other key is a local for the partial (`cache: true`
            // is one: Jbuilder has no such option), unless Action View
            // reads it as a render option too (`layout:`, `formats:`,
            // `locals:`, …), which changes what is rendered and stays
            // Unknown. A local with a literal value is kept by name: the
            // call renders the same output while the partial never
            // reads it, which `record_partial_resolve` checks. A value
            // that is not a literal is evaluated by Ruby before the
            // render, so that form stays Unknown.
            //
            // A `partial:`, `as:` or `cached:` that is not a literal
            // (`partial: "#{type.pluralize}/#{type}"`, `as: type.to_sym`)
            // is evaluated before the render, as Ruby does, and changes
            // nothing else: the positional record still names the
            // partial. A run-time `as:` is checked against the name the
            // lowered partial takes the record under when it runs.
            if block.is_none() && record_partial::is_record_position(path_arg) {
                let mut locals = Vec::new();
                let mut evals: Vec<(Symbol, &Expr)> = Vec::new();
                let options_ok = match args.len() {
                    1 => true,
                    2 => extract_hash(&args[1]).is_some_and(|opts| {
                        opts.iter().all(|(k, v)| match &*k.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => match value.as_str() {
                                "partial" | "as" | "cached" => {
                                    if !is_literal_value(v) {
                                        evals.push((value.clone(), v));
                                    }
                                    true
                                }
                                key if ACTION_VIEW_RENDER_OPTIONS.contains(&key) => false,
                                _ => {
                                    let literal = matches!(
                                        &*v.node,
                                        ExprNode::Lit {
                                            value: Literal::Nil
                                                | Literal::Bool { .. }
                                                | Literal::Int { .. }
                                                | Literal::Float { .. }
                                                | Literal::Str { .. }
                                                | Literal::Sym { .. }
                                        }
                                    );
                                    locals.push(value.clone());
                                    literal
                                }
                            },
                            _ => false,
                        })
                    }),
                    _ => false,
                };
                if !options_ok {
                    return JbStmt::Unknown;
                }
                // `as:` is a Symbol or a String: Action View `to_sym`s
                // it (`as: "entry"` binds `entry`). Any other value is
                // a name only known at run time.
                let as_value =
                    args.get(1).and_then(extract_hash).and_then(|opts| hash_get_value(opts, "as"));
                let as_name = match as_value {
                    None => None,
                    Some(v) => match &*v.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                        _ => match string_literal(v) {
                            Some(s) => Some(Symbol::from(s.as_str())),
                            // Only known at run time: in `evals`.
                            None if !is_literal_value(v) => None,
                            None => return JbStmt::Unknown,
                        },
                    },
                };
                return JbStmt::PartialRecord { arg: path_arg, as_name, locals, evals };
            }
            if block.is_some() {
                return JbStmt::Unknown;
            }
            // `json.partial! partial: P, k: v` — the options Hash alone.
            // Jbuilder renders it with every key but its own options as
            // a local.
            if let (Some(opts), 1) = (extract_hash(path_arg), args.len()) {
                // A `partial:` built at run time, outside the collection
                // form (which stays Unknown: each element would need
                // its own switch).
                if let Some(path) = hash_get_value(opts, "partial").filter(|p| dynamic_path_parts(p).is_some()) {
                    if hash_get_value(opts, "collection").is_some() {
                        return JbStmt::Unknown;
                    }
                    return match dynamic_partial_locals(opts, &["partial", "as", "collection", "cached"]).and_then(
                        |(locals, dyn_locals)| Some((bind_dynamic_object_local(locals, opts)?, dyn_locals)),
                    ) {
                        Some((locals, dyn_locals)) => JbStmt::PartialDynamic { path, locals, dyn_locals },
                        None => JbStmt::Unknown,
                    };
                }
                let Some(partial_path) = hash_get_string(opts, "partial") else {
                    return JbStmt::Unknown;
                };
                return match partial_locals(opts, &["partial", "as", "collection", "cached"])
                    .and_then(|locals| bind_object_local(locals, opts, &partial_path))
                {
                    Some(locals) => JbStmt::Partial { partial_path, locals },
                    None => JbStmt::Unknown,
                };
            }
            // `json.partial! P, k: v, …`. The Hash after the path is
            // the partial's locals, keyed by the names the partial
            // reads them under; `as:` with `collection:` is the
            // collection form again, spelled with a positional path.
            // A path built at run time (`"widgets/#{kind}"`): the same
            // locals, rendered by a switch over the partials it may name.
            // With `collection:` it is the collection form, which stays
            // Unknown.
            if dynamic_path_parts(path_arg).is_some() {
                let (locals, dyn_locals) = match args.get(1).map(|a| (extract_hash(a), args.len())) {
                    None => (Vec::new(), Vec::new()),
                    Some((Some(opts), 2)) if hash_get_value(opts, "collection").is_none() => {
                        match dynamic_partial_locals(opts, &["as"]).and_then(|(locals, dyn_locals)| {
                            Some((bind_dynamic_object_local(locals, opts)?, dyn_locals))
                        }) {
                            Some(both) => both,
                            None => return JbStmt::Unknown,
                        }
                    }
                    Some(_) => return JbStmt::Unknown,
                };
                return JbStmt::PartialDynamic { path: path_arg, locals, dyn_locals };
            }
            let partial_path = match string_literal(path_arg) {
                Some(s) => s,
                None => return JbStmt::Unknown,
            };
            let locals = match args.get(1).map(|a| (extract_hash(a), args.len())) {
                None => Vec::new(),
                Some((Some(opts), 2)) => {
                    if let (Some(item_var), Some(collection)) =
                        (hash_get_name(opts, "as"), hash_get_value(opts, "collection"))
                    {
                        let Some(locals) = inline_partial_locals(opts) else { return JbStmt::Unknown };
                        return JbStmt::ArrayPartial { collection, partial_path, item_var, locals };
                    }
                    match partial_locals(opts, &["as"])
                        .and_then(|locals| bind_object_local(locals, opts, &partial_path))
                    {
                        Some(locals) => locals,
                        None => return JbStmt::Unknown,
                    }
                }
                Some(_) => return JbStmt::Unknown,
            };
            JbStmt::Partial { partial_path, locals }
        }
        // `json.set!(K, *rest, &blk)` with a literal key is
        // `json.K(*rest, &blk)`: jbuilder 2.15.1 sends any method the
        // builder does not define to `set!`, key first, so the two
        // spellings take the same path with the same arguments. Only
        // the generic key shapes below apply: `set!(:array!, x)` writes
        // a key named `array!`, it is not `json.array!`.
        //
        // With no value, a block that names a parameter is given the
        // builder itself (`_merge_block` yields `self`), and its calls
        // go through that parameter rather than `json`, which the
        // lowering cannot follow: Unknown, and so refused. A key that
        // is not a literal is only known at run time: Unknown too.
        "set!" => {
            let Some((key, rest)) = args.split_first() else {
                return JbStmt::Unknown;
            };
            let Some(key) = set_bang_key(key) else {
                return JbStmt::Unknown;
            };
            if rest.is_empty() && block_names_a_parameter(block) {
                return JbStmt::Unknown;
            }
            classify_key(&key, rest, block)
        }
        key => classify_key(key, args, block),
    }
}

/// The generic `json.<key>(…)` shapes, where the method name (or the
/// literal key of a `set!`) is the JSON key.
fn classify_key<'a>(key: &str, args: &'a [Expr], block: &'a Option<Expr>) -> JbStmt<'a> {
    match key {
        // `json.<key> do … end` — the value is a nested object. No
        // positional args; the block body is another object template.
        key if args.is_empty() && block.is_some() => {
            let Some(block) = block else {
                return JbStmt::Unknown;
            };
            let ExprNode::Lambda { body, .. } = &*block.node else {
                return JbStmt::Unknown;
            };
            JbStmt::Nested { key: Symbol::from(key), body }
        }
        // `json.<key> col do |x| … end` — Jbuilder's `set!` with a value
        // AND a block is `array!` on the value under that key: an array
        // of objects, one per element, each built by the block. Checked
        // before the single-pair shape below, which would otherwise take
        // the collection as the value and drop the block.
        //
        // Arguments after the collection do not change that: `set!`
        // takes them as `*args` and, with a block, never reads them
        // (`json.items(col, cache: true) { … }` is the same array). The
        // one exception is JbuilderTemplate's own `set!`, which renders
        // an inline partial before the block is considered when the
        // first argument after the collection is a `partial:` + `as:`
        // Hash, whatever follows it (jbuilder 2.15.1:
        // `_partial_options?(args.first)`, i.e. `Hash === options &&
        // options.key?(:as) && options.key?(:partial)`, so the keys'
        // presence, whatever their values); that shape stays below.
        //
        // Jbuilder still evaluates those arguments before `set!` drops
        // them, so the arm only takes them when they are literals: a
        // call there (`cache: raise("bad")`, `cache: key_for(x)`) has
        // effects the lowered array would lose.
        key if !args.is_empty()
            && block.is_some()
            && args[1..].iter().all(is_literal_value)
            && !args
                .get(1)
                .and_then(extract_hash)
                .is_some_and(|opts| hash_has_key(opts, "partial") && hash_has_key(opts, "as")) =>
        {
            let Some((item_var, body)) = item_block(block) else {
                return JbStmt::Unknown;
            };
            JbStmt::PairBlock {
                key: Symbol::from(key),
                collection: &args[0],
                item_var,
                body,
            }
        }
        // `json.<key> <expr>` — single-pair shape. The method name IS
        // the JSON key; the single positional arg is the value.
        key if args.len() == 1 => JbStmt::Pair {
            key: Symbol::from(key),
            value: &args[0],
        },
        // `json.<key> obj, partial: P, as: V` — one pair rendered
        // through a partial. Shares its options with `array!` and takes
        // the same two out; what differs is that the positional is ONE
        // record, so it emits an object where `array!` emits an array.
        // A positional that is a collection renders one partial per
        // element (jbuilder 2.15.1 `_set_inline_partial`); the walker
        // picks that by the positional's type.
        //
        // `partial:`, `as:` and `cached:` are taken only as literals: Jbuilder evaluates them before it renders.
        key if args.len() == 2 => {
            let arg = &args[0];
            let Some(opts) = extract_hash(&args[1]) else {
                return JbStmt::Unknown;
            };
            let options_ok = opts.iter().all(|(k, v)| {
                matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                    if !matches!(value.as_str(), "partial" | "as" | "cached") || is_literal_value(v))
            });
            // Not with an explicit `locals:`: jbuilder then hands the partial no record.
            let Some(locals) = inline_partial_locals(opts).filter(|_| options_ok && !hash_has_key(opts, "locals")) else {
                return JbStmt::Unknown;
            };
            let (Some(partial_path), Some(as_name)) = (
                hash_get_string(opts, "partial"),
                // Not a String: jbuilder leaves it the key of the locals, and the partial finds none by its name.
                hash_get_symbol(opts, "as"),
            ) else {
                return JbStmt::Unknown;
            };
            JbStmt::PairPartial { key: Symbol::from(key), partial_path, arg, as_name, locals }
        }
        _ => JbStmt::Unknown,
    }
}

/// The key of `json.set!(key, …)` as Jbuilder writes it, when it is a
/// Symbol or String literal whose text needs no escaping in JSON (the
/// walker writes a key as it stands). `None` for anything else, which
/// the caller refuses.
fn set_bang_key(e: &Expr) -> Option<String> {
    let key = match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
        _ => string_literal(e)?,
    };
    let plain = !key.is_empty()
        && key.chars().all(|c| !c.is_control() && !matches!(c, '"' | '\\' | '<' | '>' | '&' | '\u{2028}' | '\u{2029}'));
    plain.then_some(key)
}

/// Whether a block names any parameter (`{ |g| … }`, `{ |*a| … }`).
fn block_names_a_parameter(block: &Option<Expr>) -> bool {
    matches!(block.as_ref().map(|b| &*b.node), Some(ExprNode::Lambda { params, rest_param, extra_params, block_param, .. })
        if !params.is_empty() || rest_param.is_some() || !extra_params.is_empty() || block_param.is_some())
}

/// The element variable and body of a one-parameter block,
/// `do |x| … end` / `{ |x| … }`. Anything else is not the shape.
fn item_block(block: &Option<Expr>) -> Option<(Symbol, &Expr)> {
    let block = block.as_ref()?;
    let ExprNode::Lambda { extra_params, params, rest_param: None, body, .. } = &*block.node else {
        return None;
    };
    if !extra_params.is_empty() {
        return None;
    }
    let [item_var] = params.as_slice() else {
        return None;
    };
    Some((item_var.clone(), body))
}

/// `json` parsed as a bare method call: `Send { recv: None, method:
/// "json", args: [] }`. Anything else fails the discriminator.
/// Whether `e` reads the template's builder anywhere: a `json.<x>`
/// call or a bare `json`.
fn mentions_json(e: &Expr) -> bool {
    if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
        if method.as_str() == "json" && args.is_empty() {
            return true;
        }
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || mentions_json(c));
    found
}

/// The names of an `extract!`/`array!` attribute list, when every one is
/// a literal: a Symbol, or a String, which Jbuilder writes as given just
/// the same. A String is taken only when it is a method name the
/// lowered `record.<name>` read can spell. `None` for anything else.
fn literal_attribute_names(args: &[Expr]) -> Option<Vec<Symbol>> {
    args.iter()
        .map(|a| match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
            ExprNode::Lit { value: Literal::Str { value } } if is_plain_method_name(value) => {
                Some(Symbol::from(value.as_str()))
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        // A name given twice is one pair, where it was first.
        .map(|names| names.into_iter().fold(Vec::new(), |mut kept, n| {
            if !kept.contains(&n) {
                kept.push(n);
            }
            kept
        }))
}

fn is_plain_method_name(name: &str) -> bool {
    let body = name.strip_suffix(['?', '!']).unwrap_or(name);
    let mut chars = body.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_ascii_lowercase())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// `json.array! col, :a, :b`: `emit_array_block` over the element
/// block `{ |__item| json.extract!(__item, :a, :b) }`, which is what
/// Jbuilder runs for each element.
///
/// Only over a collection whose elements are known to be records: one
/// the template names by a model (`widgets`, typed `Array[Widget]` as
/// the template's parameter is). The element then reads its temporal
/// columns from their storage text, as the template argument's do.
/// Jbuilder reads a Hash element with `fetch` instead, and a collection
/// of anything else is not known to answer `element.a`, so any other
/// collection is refused rather than lowered to a read that raises.
fn emit_array_extract(collection: &Expr, attrs: &[Symbol], ctx: &Ctx) -> Vec<Expr> {
    let models: Vec<String> = ctx.models.iter().cloned().collect();
    let model = match &*collection.node {
        ExprNode::Var { name, .. } => Some(name.as_str()),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(method.as_str())
        }
        _ => None,
    }
    .and_then(|name| match crate::lower::view_to_library::ivar_ty(name, &models) {
        crate::ty::Ty::Array { elem } => match &*elem {
            crate::ty::Ty::Class { id, .. } => Some(id.0.as_str().to_string()),
            _ => None,
        },
        _ => None,
    });
    let Some(model) = model else {
        crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
            file: String::new(),
            message: "jbuilder: `json.array!` with attribute names over a collection whose elements are not known to be records"
                .to_string(),
        });
        return vec![unsupported_stmt(
            collection.span,
            "jbuilder array! with attribute names over an untyped collection",
            "only a collection named by its model (`@widgets`) is lowered; Jbuilder reads a Hash element with fetch and other elements by method",
        )];
    };
    let item = Symbol::from("__item");
    let mut args = vec![var_ref(item.clone())];
    args.extend(attrs.iter().map(|a| {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: a.clone() } })
    }));
    let json = send(None, "json", Vec::new(), None, false);
    let body = send(Some(json), "extract!", args, None, true);
    let mut inner = ctx.clone();
    inner.arg_name = item.as_str().to_string();
    inner.arg_columns = ctx.model_columns.get(&model).cloned().unwrap_or_default();
    inner.arg_model = Some(model);
    emit_array_block(collection, &item, &body, &inner)
}

/// The records `value` reads when it is an association reader on a
/// record of a known model (`@tag.thing`): `Some(None)` for a reader
/// whose class the row decides and the app gives no closed set of.
fn association_read(value: &Expr, ctx: &Ctx) -> Option<Option<RecordValue>> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*value.node else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    let owner = record_model_of(recv, ctx)?;
    ctx.record_shapes.reader(&owner, method)
}

/// The model of the record `obj` is: its static type, else the
/// template argument's model when `obj` is that argument.
fn record_model_of(obj: &Expr, ctx: &Ctx) -> Option<String> {
    match ctx.span_types.get(&obj.span).and_then(|t| ctx.record_shapes.of_ty(t)) {
        Some(RecordValue::One(m)) => Some(m),
        Some(RecordValue::Many(_) | RecordValue::OneOf(_)) => None,
        None => ctx.arg_model.clone().filter(|_| obj_is_named_local(obj, &ctx.arg_name)),
    }
}

fn item_model_of(obj: &Expr, ctx: &Ctx) -> Option<String> {
    let ExprNode::Var { name, .. } = &*obj.node else { return None };
    ctx.item_models.get(name).cloned()
}

/// The JSON of `value`, a record or records of one model, as Active
/// Record's `as_json` writes it: the object `json.extract!(record,
/// *attributes)` builds (`null` for a nil record), or an array of
/// them. A record of a closed set of models is written by a switch on
/// its class, each branch its model's object, raising for a class
/// outside the set. Refused, with the reason, when a model's `as_json`
/// is not its columns or the record's class is not known (`record` is
/// None: a polymorphic reader with no recorded targets).
fn record_value_or_refusal(value: Expr, record: Option<&RecordValue>, span: Span, ctx: &Ctx) -> Vec<Expr> {
    let refuse = |why: &str| {
        crate::ingest::survey::record(&crate::ingest::IngestError::Unsupported {
            file: String::new(),
            message: format!("jbuilder: a record as a value, which Jbuilder encodes with `as_json`: {why}"),
        });
        vec![unsupported_stmt(span, "jbuilder record value", why)]
    };
    let Some(record) = record else {
        return refuse("a polymorphic association's record is of the class its row names, and the app declares no closed set of them");
    };
    // `json.extract!(<var>, *attributes)` for `model`, with the context
    // that writes it.
    let extract = |var: &Symbol, model: &str| -> Result<(Expr, Ctx), &'static str> {
        let attrs = ctx.record_shapes.attributes(model)?;
        let mut args = vec![var_ref(var.clone())];
        args.extend(attrs.iter().map(|a| {
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: a.clone() } })
        }));
        let json = send(None, "json", Vec::new(), None, false);
        let mut inner = ctx.clone();
        inner.arg_name = var.as_str().to_string();
        inner.arg_columns = ctx.model_columns.get(model).cloned().unwrap_or_default();
        inner.arg_model = Some(model.to_string());
        Ok((send(Some(json), "extract!", args, None, true), inner))
    };
    let models: Vec<&str> = match record {
        RecordValue::Many(model) => {
            let item = Symbol::from("__item");
            return match extract(&item, model) {
                Ok((stmt, inner)) => emit_array_block(&value, &item, &stmt, &inner),
                Err(why) => refuse(why),
            };
        }
        RecordValue::One(model) => vec![model.as_str()],
        RecordValue::OneOf(models) => models.iter().map(String::as_str).collect(),
    };
    let n = ctx.temps.get();
    ctx.temps.set(n + 1);
    let rec = fresh_local(&format!("__rec{n}"), ctx);
    let object = |model: &str| -> Result<Expr, &'static str> {
        let (stmt, inner) = extract(&rec, model)?;
        Ok(seq(emit_object_filled(&[&stmt], &inner).0))
    };
    let mut branch = match record {
        // One model: its object, the class unchecked as before.
        RecordValue::One(model) => match object(model) {
            Ok(o) => o,
            Err(why) => return refuse(why),
        },
        _ => {
            let mut switch = raise_outside_set("jbuilder record value", &models);
            for model in models.iter().rev() {
                match object(model) {
                    Ok(o) => switch = is_a_branch(&rec, model, o, switch),
                    Err(why) => return refuse(why),
                }
            }
            switch
        }
    };
    branch = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(Some(var_ref(rec.clone())), "nil?", Vec::new(), None, false),
            then_branch: io_append_lit(&ctx.accumulator, "null"),
            else_branch: branch,
        },
    );
    let bind = Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: LValue::Var { id: VarId(0), name: rec }, value },
    );
    vec![bind, branch]
}

fn is_json_receiver(recv: &Expr) -> bool {
    matches!(
        &*recv.node,
        ExprNode::Send {
            recv: None,
            method,
            args,
            ..
        } if method.as_str() == "json" && args.is_empty()
    )
}

/// Whether a value of type `ty` is always a collection: an Array, a
/// Relation or an association collection, never nil.
fn is_collection_ty(ty: &crate::ty::Ty) -> bool {
    use crate::ty::Ty;
    match ty {
        Ty::Array { .. } | Ty::Relation { .. } => true,
        Ty::Class { id, .. } => id.0.as_str().ends_with("Relation") || id.0.as_str().ends_with("CollectionProxy"),
        _ => false,
    }
}

/// Whether `stmt` is a call on the template's builder, `json.<m>(…)`.
fn is_json_send(stmt: &Expr) -> bool {
    matches!(&*stmt.node, ExprNode::Send { recv: Some(recv), .. } if is_json_receiver(recv))
}

fn extract_hash<'a>(e: &'a Expr) -> Option<&'a [(Expr, Expr)]> {
    if let ExprNode::Hash { entries, .. } = &*e.node {
        Some(entries.as_slice())
    } else {
        None
    }
}

fn hash_get_string(entries: &[(Expr, Expr)], key: &str) -> Option<String> {
    for (k, v) in entries {
        if let ExprNode::Lit {
            value: Literal::Sym { value },
        } = &*k.node
        {
            if value.as_str() == key {
                return string_literal(v);
            }
        }
    }
    None
}

/// A literal, or an Array/Hash of literals: evaluating it has no
/// effect, so dropping it unevaluated changes nothing.
fn is_literal_value(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_literal_value),
        ExprNode::Hash { entries, .. } => entries
            .iter()
            .all(|(k, v)| is_literal_value(k) && is_literal_value(v)),
        _ => false,
    }
}

/// Whether the Hash has a Symbol key `key`, whatever its value.
fn hash_has_key(entries: &[(Expr, Expr)], key: &str) -> bool {
    hash_get_value(entries, key).is_some()
}

/// The VALUE under a Symbol key, whatever its shape — the collection
/// expression of a `partial!`/`array!` options hash. Its siblings take
/// a String or a Symbol out; this one takes the expression itself.
fn hash_get_value<'a>(entries: &'a [(Expr, Expr)], key: &str) -> Option<&'a Expr> {
    for (k, v) in entries {
        if let ExprNode::Lit {
            value: Literal::Sym { value },
        } = &*k.node
        {
            if value.as_str() == key {
                return Some(v);
            }
        }
    }
    None
}

/// A name Action View `to_sym`s: `as: :post` or `as: "post"`.
fn hash_get_name(entries: &[(Expr, Expr)], key: &str) -> Option<Symbol> {
    hash_get_symbol(entries, key).or_else(|| hash_get_string(entries, key).map(|s| Symbol::from(s.as_str())))
}

fn hash_get_symbol(entries: &[(Expr, Expr)], key: &str) -> Option<Symbol> {
    for (k, v) in entries {
        if let ExprNode::Lit {
            value: Literal::Sym { value },
        } = &*k.node
        {
            if value.as_str() == key {
                if let ExprNode::Lit {
                    value: Literal::Sym { value: vsym },
                } = &*v.node
                {
                    return Some(vsym.clone());
                }
            }
        }
    }
    None
}

/// The locals a `json.partial!` options Hash renders its partial
/// with: each Symbol key but the options in `skip`, with its value, or
/// the entries of an explicit `locals:` Hash, which Jbuilder then takes
/// instead. None when a key is not a Symbol literal, or `locals:` is
/// not a literal Hash or comes with other locals: names the call does
/// not spell out.
fn partial_locals<'a>(entries: &'a [(Expr, Expr)], skip: &[&str]) -> Option<Vec<(Symbol, &'a Expr)>> {
    let mut out: Vec<(Symbol, &'a Expr)> = Vec::new();
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node else {
            return None;
        };
        if !skip.contains(&value.as_str()) {
            out.push((value.clone(), v));
        }
    }
    match out.iter().position(|(k, _)| k.as_str() == "locals") {
        None => Some(out),
        Some(_) if out.len() == 1 => partial_locals(extract_hash(out[0].1)?, &[]),
        Some(_) => None,
    }
}

/// The locals of a one-partial render with an `object:` option: Action
/// View also binds the object under `as:`, or under the partial's own
/// name (`gadget` for `gadgets/gadget`), as it binds the record of
/// `json.partial!(record)`. `object` stays a local too
/// (`local_assigns[:object]` is set in Rails). None when `as:` is not
/// a literal name.
fn bind_object_local<'a>(
    mut locals: Vec<(Symbol, &'a Expr)>,
    opts: &'a [(Expr, Expr)],
    partial_path: &str,
) -> Option<Vec<(Symbol, &'a Expr)>> {
    let Some(object) = hash_get_value(opts, "object") else {
        return Some(locals);
    };
    let name = match hash_get_value(opts, "as") {
        None => {
            let base = partial_path.rsplit('/').next().unwrap_or(partial_path);
            Symbol::from(base.trim_start_matches('_'))
        }
        Some(v) => match &*v.node {
            ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
            _ => Symbol::from(string_literal(v)?.as_str()),
        },
    };
    if !locals.iter().any(|(k, _)| *k == name) {
        locals.push((name, object));
    }
    Some(locals)
}

/// `bind_object_local` for a path built at run time: an `object:` is
/// bound under `as:`, and without one under the partial's own name,
/// which only the run time knows, so that call is None.
fn bind_dynamic_object_local<'a>(
    locals: Vec<(Symbol, &'a Expr)>,
    opts: &'a [(Expr, Expr)],
) -> Option<Vec<(Symbol, &'a Expr)>> {
    if hash_get_value(opts, "object").is_some() && hash_get_value(opts, "as").is_none() {
        return None;
    }
    bind_object_local(locals, opts, "")
}

/// A partial path built at run time: its fixed text around and between
/// its interpolations, and the interpolated values.
/// `"widgets/#{kind}"` is `(["widgets/", ""], [kind])`, and
/// `"#{type.pluralize}/#{type}"` is `(["", "/", ""], [type.pluralize,
/// type])`. None for any other String, and for interpolations with no
/// fixed text at all, which may name any partial of the app.
fn dynamic_path_parts(e: &Expr) -> Option<(Vec<String>, Vec<&Expr>)> {
    let ExprNode::StringInterp { parts } = &*e.node else {
        return None;
    };
    let (mut texts, mut values) = (vec![String::new()], Vec::new());
    for part in parts {
        match part {
            InterpPart::Text { value: t } => texts.last_mut().expect("a text").push_str(t),
            InterpPart::Expr { expr } => {
                values.push(expr);
                texts.push(String::new());
            }
        }
    }
    (!values.is_empty() && texts.iter().any(|t| !t.is_empty())).then_some((texts, values))
}

/// Whether `candidate` is `texts` with a value, which may be empty, in
/// place of each interpolation between them. Leftmost placement of each
/// fixed text decides it: a later one only leaves the rest less room.
fn matches_dynamic_path(candidate: &str, texts: &[String]) -> bool {
    let (first, rest) = texts.split_first().expect("a text");
    let Some(mut tail) = candidate.strip_prefix(first.as_str()) else {
        return false;
    };
    let (last, middle) = rest.split_last().expect("an interpolation");
    for text in middle {
        let Some(at) = tail.find(text.as_str()) else {
            return false;
        };
        tail = &tail[at + text.len()..];
    }
    tail.ends_with(last.as_str())
}

/// The locals of a `json.partial!` with a path built at run time:
/// `partial_locals`, and the locals whose name is not a literal
/// (`type.to_sym => record`), key then value, in source order. None
/// for a key that is a literal but not a Symbol, and for `locals:`
/// beside a run-time key.
fn dynamic_partial_locals<'a>(
    entries: &'a [(Expr, Expr)],
    skip: &[&str],
) -> Option<(Vec<(Symbol, &'a Expr)>, Vec<(&'a Expr, &'a Expr)>)> {
    let dyn_locals: Vec<(&Expr, &Expr)> =
        entries.iter().filter(|(k, _)| !matches!(&*k.node, ExprNode::Lit { .. })).map(|(k, v)| (k, v)).collect();
    if dyn_locals.is_empty() {
        return partial_locals(entries, skip).map(|locals| (locals, Vec::new()));
    }
    let mut locals = Vec::new();
    for (k, v) in entries {
        match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "locals" => return None,
            ExprNode::Lit { value: Literal::Sym { value } } => {
                if !skip.contains(&value.as_str()) {
                    locals.push((value.clone(), v));
                }
            }
            ExprNode::Lit { .. } => return None,
            // A run-time key after a literal local may replace it (the
            // Hash keeps the last value of a key), and is evaluated after
            // it: only run-time keys first are lowered, which a literal
            // local of the same name then replaces, as the lowering does.
            _ if !locals.is_empty() => return None,
            _ => {}
        }
    }
    Some((locals, dyn_locals))
}

fn string_literal(e: &Expr) -> Option<String> {
    if let ExprNode::Lit {
        value: Literal::Str { value },
    } = &*e.node
    {
        Some(value.clone())
    } else {
        None
    }
}

// ── emitters ────────────────────────────────────────────────────────

/// The locals `json.<key> x, partial: P, as: V, k: v` and `array!` hand the partial beside the record, or `None` where an
/// option changes what is rendered (`layout:`).
fn inline_partial_locals(opts: &[(Expr, Expr)]) -> Option<Vec<(Symbol, &Expr)>> {
    // Not dropped where evaluating one does something.
    if ["formats", "handlers"].iter().any(|key| hash_get_value(opts, key).is_some_and(|v| !is_literal_value(v))) {
        return None;
    }
    let locals = partial_locals(opts, &["partial", "as", "collection", "cached", "formats", "handlers"])?;
    // The list is read before the locals, as a positional one is; one written after a local that is evaluated is not.
    let before = opts.iter().take_while(|(key, _)| !matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "collection"));
    if hash_has_key(opts, "collection") && before.clone().any(|(_, v)| !is_literal_value(v) && !matches!(&*v.node, ExprNode::Var { .. })) {
        return None;
    }
    (!locals.iter().any(|(name, _)| ACTION_VIEW_RENDER_OPTIONS.contains(&name.as_str()))).then_some(locals)
}

/// Those locals read from names bound before the array: Ruby evaluates each once, not once an element.
/// The record or the list a partial is rendered over, read before the locals beside it are evaluated.
fn bind_rendered(value: &Expr, locals: &[(Symbol, &Expr)], ctx: &Ctx) -> (Vec<Expr>, Expr) {
    if locals.iter().all(|(_, v)| is_literal_value(v) || matches!(&*v.node, ExprNode::Var { .. })) {
        return (Vec::new(), value.clone());
    }
    let local = fresh_local("jb_over", ctx);
    let value = rewrite_h_escape(&rewrite_route_helpers(value, ctx));
    let bind = Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: local.clone() }, value });
    (vec![bind], var_ref(local))
}

fn bind_partial_locals(locals: &[(Symbol, &Expr)], record: &Symbol, ctx: &Ctx) -> (Vec<Expr>, Vec<(Symbol, Expr)>) {
    let mut stmts = Vec::new();
    let mut bound = Vec::new();
    // A list or a Hash too: every element's partial is handed the same one.
    let inline = |value: &Expr| is_literal_value(value) && !matches!(&*value.node, ExprNode::Array { .. } | ExprNode::Hash { .. });
    // Where one is evaluated, it may assign a variable another names.
    let evaluates = locals.iter().any(|(_, value)| !inline(value) && !matches!(&*value.node, ExprNode::Var { .. }));
    for (name, value) in locals {
        // Not a variable by the record's name: the block's parameter hides it.
        if inline(value) || (!evaluates && matches!(&*value.node, ExprNode::Var { name, .. } if name != record)) {
            bound.push((name.clone(), (*value).clone()));
            continue;
        }
        let local = fresh_local(&format!("jb_local_{}", name.as_str()), ctx);
        let value = rewrite_h_escape(&rewrite_route_helpers(value, ctx));
        stmts.push(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: local.clone() }, value }));
        bound.push((name.clone(), var_ref(local)));
    }
    (stmts, bound)
}

fn emit_array_partial(
    collection: &Expr,
    partial_path: &str,
    item_var: &Symbol,
    locals: &[(Symbol, Expr)],
    ctx: &Ctx,
) -> Vec<Expr> {
    // io << "["
    // io << collection.map { |item_var| Views::<Module>.<p>_json(item_var) }.join(",")
    // io << "]"
    //
    // map+join (rather than each + mutable first-flag or each_with_index)
    // emits idiomatically in both Ruby and TypeScript. The earlier
    // mutable-flag pattern triggered TS's "used before declaration"
    // when an inner `first = false` re-declared the outer binding;
    // each_with_index lacks a direct TS mapping. map+join avoids both.
    let mut out: Vec<Expr> = Vec::new();
    out.push(io_append_lit(&ctx.accumulator, "["));

    let mut all = vec![(item_var.clone(), var_ref(item_var.clone()))];
    all.extend(locals.iter().cloned());
    let partial_call = partial_call(partial_path, all, ctx);

    let block = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
            params: vec![item_var.clone()],
            block_param: None,
            block_locals: Vec::new(),
            body: partial_call,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );

    let mapped = send(
        Some(collection.clone()),
        "map",
        Vec::new(),
        Some(block),
        false,
    );
    let joined = send(Some(mapped), "join", vec![lit_str(",".to_string())], None, true);
    out.push(io_append_call(&ctx.accumulator, joined));
    out.push(io_append_lit(&ctx.accumulator, "]"));
    out
}

/// An array with one element per member of `collection`, each element
/// the JSON the block's body builds for it:
///
///   __col0 = col
///   io << "["
///   if !(__col0.nil?)
///     io << __col0.map do |x|
///       io_x = String.new
///       io_x << "{" … io_x << "}"
///       io_x
///     end.join(",")
///   end
///   io << "]"
///
/// Same map+join as `emit_array_partial`; the element is the block's
/// body walked as a template of its own, into its own accumulator. A
/// body that is one `json.partial!` call is that call, without the
/// accumulator around it. The collection is bound once to a `__col<n>`
/// local, so an expression (`@widget.parts`) is not evaluated twice by
/// the nil check and the `map`.
fn emit_array_block(collection: &Expr, item_var: &Symbol, body: &Expr, ctx: &Ctx) -> Vec<Expr> {
    let stmts = flatten_cache_blocks(stmts_of(body));
    let single_partial = match stmts.as_slice() {
        [only] => match classify(only) {
            JbStmt::Partial { partial_path, locals } => Some((partial_path, locals)),
            _ => None,
        },
        _ => None,
    };
    // A one-call element reads as a one-line `{ |x| … }`; a built one
    // is several statements and takes `do |x| … end`.
    let block_style = if single_partial.is_some() {
        crate::expr::BlockStyle::Brace
    } else {
        crate::expr::BlockStyle::Do
    };
    // Whether every element sets a pair: a partial may set nothing,
    // unless its template always does.
    let filled;
    let element = match single_partial {
        Some((partial_path, locals)) => {
            filled = partial_always_filled(&partial_path, ctx);
            // The arguments get the rewrites a `PairPartial` argument
            // gets (`<x>_url` to its absolute URL, `h`).
            let locals = locals
                .iter()
                .map(|(k, v)| (k.clone(), rewrite_h_escape(&rewrite_route_helpers(v, ctx))))
                .collect();
            partial_call(&partial_path, locals, ctx)
        }
        None => {
            let mut inner = ctx.clone();
            inner.accumulator = format!("{}_{}", ctx.accumulator, item_var.as_str());
            match pair_record(collection, ctx) {
                Some(Some(RecordValue::Many(model))) => inner.item_models.insert(item_var.clone(), model),
                _ => inner.item_models.remove(item_var),
            };
            let mut exprs = vec![assign_accumulator_string_new(&inner.accumulator)];
            let (object, always) = emit_object_filled(&stmts, &inner);
            filled = always;
            exprs.extend(object);
            let mut result = var_ref(Symbol::from(inner.accumulator.as_str()));
            result.set_hint(Some(IrHint::StringBuilderResult));
            exprs.push(result);
            seq(exprs)
        }
    };

    let block = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda { extra_params: Vec::new(),
            rest_param: None,
            params: vec![item_var.clone()],
            block_param: None,
            block_locals: Vec::new(),
            body: element,
            block_style,
        },
    );
    let n = ctx.temps.get();
    ctx.temps.set(n + 1);
    let col = fresh_local(&format!("__col{n}"), ctx);
    let bind = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: col.clone() },
            value: collection.clone(),
        },
    );
    let mut mapped = send(Some(var_ref(col.clone())), "map", Vec::new(), Some(block), false);
    // Jbuilder drops an element whose block sets nothing
    // (`_map_collection` deletes BLANK): `.reject { |e| e == "{}" }`
    // when an element may be empty. Only an empty object is `{}`.
    if !filled {
        let el = Symbol::from("__el");
        let is_blank = send(Some(var_ref(el.clone())), "==", vec![lit_str("{}".to_string())], None, false);
        let reject = Expr::new(
            Span::synthetic(),
            ExprNode::Lambda {
                extra_params: Vec::new(),
                rest_param: None,
                params: vec![el],
                block_param: None,
                block_locals: Vec::new(),
                body: is_blank,
                block_style: crate::expr::BlockStyle::Brace,
            },
        );
        mapped = send(Some(mapped), "reject", Vec::new(), Some(reject), false);
    }
    let joined = send(Some(mapped), "join", vec![lit_str(",".to_string())], None, true);
    // Jbuilder's `array!` answers `[]` for a nil collection, and
    // `json.<key>(nil) { … }` goes through it.
    let present = send(
        Some(send(Some(var_ref(col)), "nil?", Vec::new(), None, false)),
        "!",
        Vec::new(),
        None,
        false,
    );
    vec![
        bind,
        io_append_lit(&ctx.accumulator, "["),
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: present,
                then_branch: io_append_call(&ctx.accumulator, joined),
                else_branch: seq(Vec::new()),
            },
        ),
        io_append_lit(&ctx.accumulator, "]"),
    ]
}

/// The partial path `json.partial!(record, …)` renders: Active Model's
/// `to_partial_path`, `"<plural>/<singular>"` of the record's model
/// (`widgets/widget` for a `Widget`), under the namespace of the
/// template's own directory (`admin/widgets/widget` from
/// `admin/widgets/`), which is Action View's
/// `prefix_partial_path_with_controller_namespace` default. The model
/// is the record's static type (`record_partial::record_sites`), not
/// the name of the local that holds it. Unresolved when that type is
/// not one model, or when `as:` names the partial's local something
/// other than the model's singular: the lowered partial takes its
/// record under that singular, and a partial reading the `as:` name
/// would not find it.
///
/// A record of a closed set of models (a union's members, a
/// polymorphic reader's targets) has one `(path, local, model)` per
/// member, which `record_partial_call` switches over.
fn record_partial_path(
    arg: &Expr,
    as_name: Option<&Symbol>,
    resource_dir: &str,
    sites: &record_partial::RecordSites,
) -> Result<RecordBranches, Unresolved> {
    let record = sites.get(&arg.span).cloned().unwrap_or(Err(Unresolved::Unknown))?;
    let branches = record
        .names
        .into_iter()
        .map(|model| {
            let (path, element) = record_partial::model_partial_path(&model, resource_dir);
            if let Some(a) = as_name.filter(|a| **a != element) {
                return Err(Unresolved::As { model, as_name: a.clone() });
            }
            Ok((path, element, model))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RecordBranches { branches, switched: record.switched })
}

/// The keys of a `render` options Hash that Action View reads itself
/// (the renderers' options, and the lookup details `extract_details`
/// takes): passed to `json.partial!` they are locals too, but they
/// also change which template renders and how, so a call with one is
/// not lowered as a plain record partial.
const ACTION_VIEW_RENDER_OPTIONS: &[&str] = &[
    "action", "assigns", "body", "collection", "content_type", "file", "formats", "handlers", "html",
    "inline", "json", "layout", "locale", "locals", "object", "plain", "prefixes", "renderable",
    "spacer_template", "status", "template", "type", "variant", "variants",
];

/// Names that let a template read a local it does not name: a
/// partial mentioning one may read any local a call passes.
const READS_ANY_LOCAL: &[&str] = &["local_assigns", "binding", "eval", "local_variables"];

/// `record_partial_path`, and the check that each partial it renders
/// never reads the literal `locals` the call passes besides the record.
/// Rails binds them, the lowered call does not; a partial that never
/// names them renders the same either way. One that names one (or
/// reads its locals through `local_assigns`) depends on it, and the
/// lowered partial has no parameter for it.
fn record_partial_resolve(
    arg: &Expr,
    as_name: Option<&Symbol>,
    locals: &[Symbol],
    ctx: &Ctx,
) -> Result<RecordBranches, Unresolved> {
    let record = record_partial_path(arg, as_name, &ctx.resource_dir, &ctx.record_sites)?;
    for (path, _, _) in &record.branches {
        let (mod_path, method) = partial_target(path, &ctx.resource_dir, &ctx.partials.stems);
        let names = ctx.partials.names.get(&partial_key(&mod_path, &method));
        for local in locals {
            let read = names.is_none_or(|names| {
                names.contains(local) || READS_ANY_LOCAL.iter().any(|n| names.contains(&Symbol::from(*n)))
            });
            if read {
                return Err(Unresolved::ReadsLocal { partial: path.clone(), local: local.clone() });
            }
        }
    }
    Ok(record)
}

/// The `(path, local, model)` of each model a record may be, and
/// whether its class is switched on.
struct RecordBranches {
    branches: Vec<(String, Symbol, String)>,
    switched: bool,
}

/// The statements and the call that render `arg`'s partial. One model:
/// its partial's call. A closed set: the record bound once and a switch
/// on its class, each branch calling its model's partial, and a raise
/// for a record of any other class, whose partial was not lowered:
///
///   __rec0 = <arg>
///   __part0 = ""
///   if __rec0.is_a?(Widget) then __part0 = Views::Widgets.widget_json(__rec0)
///   elsif __rec0.is_a?(Gadget) then __part0 = Views::Gadgets.gadget_json(__rec0)
///   else raise("…") end
///
/// `evals` (options that are not literals) are bound after the record,
/// in source order, as Ruby evaluates them. A run-time `as:` among them
/// names the local the record is bound under. Each branch whose partial
/// reads its record by the model's own name checks it, and any other
/// name raises the `NameError` the partial raises in Rails, where that
/// name is unbound:
///
///   __rec0 = <arg>
///   __opt0_as = <as>
///   __part0 = ""
///   if __opt0_as.to_s == "widget" then __part0 = Views::Widgets.widget_json(__rec0)
///   else raise NameError.new("undefined local variable or method 'widget'") end
fn record_partial_call(
    arg: &Expr,
    record: &RecordBranches,
    evals: &[(Symbol, &Expr)],
    ctx: &Ctx,
) -> (Vec<Expr>, Expr) {
    let branches = &record.branches;
    if let ([(path, local, _)], false, true) = (branches.as_slice(), record.switched, evals.is_empty()) {
        return (Vec::new(), partial_call(path, vec![(local.clone(), arg.clone())], ctx));
    }
    let n = ctx.temps.get();
    ctx.temps.set(n + 1);
    let rec = fresh_local(&format!("__rec{n}"), ctx);
    let part = fresh_local(&format!("__part{n}"), ctx);
    let assign = |name: &Symbol, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value })
    };
    let mut stmts = vec![assign(&rec, arg.clone())];
    let mut as_var = None;
    for (key, value) in evals {
        let name = fresh_local(&format!("__opt{n}_{key}"), ctx);
        stmts.push(assign(&name, rewrite_h_escape(&rewrite_route_helpers(value, ctx))));
        if key.as_str() == "as" {
            as_var = Some(name);
        }
    }
    let models: Vec<&str> = branches.iter().map(|(_, _, m)| m.as_str()).collect();
    let mut switch = raise_outside_set("jbuilder partial! of a record", &models);
    for (i, (path, local, model)) in branches.iter().enumerate().rev() {
        let call = partial_call(path, vec![(local.clone(), var_ref(rec.clone()))], ctx);
        let mut render = assign(&part, call);
        if let Some(as_var) = as_var.as_ref().filter(|_| partial_reads_local(path, local, ctx)) {
            let name = send(Some(var_ref(as_var.clone())), "to_s", Vec::new(), None, false);
            let error = crate::lower::controller_to_library::rewrites::typed_exception_const(&["NameError"], Span::synthetic());
            let message = lit_str(format!("undefined local variable or method '{local}'"));
            // A nil or false `as:` is no `as:`: the model's own name.
            let unset = send(Some(var_ref(as_var.clone())), "!", Vec::new(), None, false);
            let same = send(Some(name), "==", vec![lit_str(local.as_str().to_string())], None, false);
            render = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: unset, right: same },
                    ),
                    then_branch: render,
                    else_branch: Expr::new(
                        Span::synthetic(),
                        ExprNode::Raise { value: send(Some(error), "new", vec![message], None, true) },
                    ),
                },
            );
        }
        switch = if record.switched {
            is_a_branch(&rec, model, render, switch)
        } else {
            debug_assert_eq!(i, 0);
            render
        };
    }
    stmts.push(assign(&part, lit_str(String::new())));
    stmts.push(switch);
    (stmts, var_ref(part))
}

/// Whether the partial at `path` may read `local`: it names it, or
/// reads its locals some other way (`READS_ANY_LOCAL`). A partial with
/// no jbuilder template is taken to read it.
fn partial_reads_local(path: &str, local: &Symbol, ctx: &Ctx) -> bool {
    let (mod_path, method) = partial_target(path, &ctx.resource_dir, &ctx.partials.stems);
    ctx.partials.names.get(&partial_key(&mod_path, &method)).is_none_or(|names| {
        names.contains(local) || READS_ANY_LOCAL.iter().any(|n| names.contains(&Symbol::from(*n)))
    })
}

/// `if <rec>.is_a?(<Model>) then <then> else <otherwise> end`.
fn is_a_branch(rec: &Symbol, model: &str, then: Expr, otherwise: Expr) -> Expr {
    let class = const_path(&model.split("::").map(Symbol::from).collect::<Vec<_>>());
    Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(Some(var_ref(rec.clone())), "is_a?", vec![class], None, true),
            then_branch: then,
            else_branch: otherwise,
        },
    )
}

/// The `else` of a switch over a closed set of models: a record of a
/// class outside it raises rather than render a shape nobody lowered.
fn raise_outside_set(construct: &str, models: &[&str]) -> Expr {
    let message = format!("roundhouse: {construct} of a class other than {}", models.join(", "));
    send(None, "raise", vec![lit_str(message)], None, true)
}

/// The literal paths a partial path built at run time may evaluate to
/// that name one of the app's jbuilder partials, in name order:
/// `"widgets/widget"` for `widgets/_widget.json.jbuilder`, and also
/// `"widget"` from a template in `widgets/`, where a path with no
/// slash is looked up (`partial_target`). Each keeps the path's fixed
/// text around its values.
fn dynamic_partial_candidates(path: &Expr, resource_dir: &str, partials: &[String]) -> Vec<String> {
    let Some((texts, _)) = dynamic_path_parts(path) else {
        return Vec::new();
    };
    let mut out: Vec<String> = partials
        .iter()
        .flat_map(|full| {
            let local = full
                .rsplit_once('/')
                .filter(|(dir, _)| *dir == resource_dir)
                .map(|(_, stem)| stem.to_string());
            std::iter::once(full.clone()).chain(local)
        })
        .filter(|c| matches_dynamic_path(c, &texts))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The span of every `json.partial!` with a path built at run time that
/// lowers to a switch (`dynamic_partial_call`), whose fallback raises
/// `ActionView::MissingTemplate`. Only the ruby family and Spinel ship
/// that class: `project`'s availability gate ledgers it here on any
/// other target, as it does for the controller's raise of it.
pub(crate) fn dynamic_partial_raise_spans(app: &App) -> Vec<Span> {
    fn walk(e: &Expr, dir: &str, paths: &[String], out: &mut Vec<Span>) {
        if let ExprNode::Send { recv: Some(recv), block: None, .. } = &*e.node {
            if is_json_receiver(recv) {
                if let JbStmt::PartialDynamic { path, .. } = classify(e) {
                    if !dynamic_partial_candidates(path, dir, paths).is_empty() {
                        out.push(e.span);
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| walk(c, dir, paths, out));
    }
    let views: Vec<&View> = app.views.iter().filter(|v| v.jbuilder && !v.analysis_only).collect();
    let paths = jbuilder_partial_paths(&views);
    let mut out = Vec::new();
    for v in &views {
        let (dir, _) = split_view_name(v.name.as_str());
        walk(&v.body, dir, &paths, &mut out);
    }
    out
}

/// Every jbuilder partial of the app as the path that names it from
/// anywhere: `widgets/widget` for `widgets/_widget.json.jbuilder`.
fn jbuilder_partial_paths(views: &[&View]) -> Vec<String> {
    let mut out: Vec<String> = views
        .iter()
        .filter_map(|v| {
            let (dir, base) = split_view_name(v.name.as_str());
            base.strip_prefix('_').map(|stem| format!("{dir}/{stem}"))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The statements and the value that render a partial whose path is
/// built at run time: each interpolated value bound once, the path
/// rebuilt from them, and a switch over the literal paths it may be
/// (`dynamic_partial_candidates`), each branch rendering its partial as
/// a literal path would with the same `locals`. Any other path raises
/// the `ActionView::MissingTemplate` Action View raises for a partial
/// it cannot find. `prepare` is applied to each interpolated value as
/// the caller applies it to the locals. None when no partial of the app
/// matches.
///
///   __kind0 = <value>
///   __path0 = "widgets/#{__kind0}"
///   __part0 = ""
///   if __path0 == "widgets/gadget" then __part0 = Views::Widgets.gadget_json(…)
///   elsif __path0 == "widgets/widget" then __part0 = Views::Widgets.widget_json(…)
///   else raise ActionView::MissingTemplate.new("Missing partial widgets/_#{__kind0}") end
///
/// A second value is `__kind0_1`, and so on. A local whose name is only
/// known at run time (`dyn_locals`, already prepared) is bound once, its
/// name as a String, and passed to the parameter of each partial that
/// takes that name (`partial_call_with`).
fn dynamic_partial_call(
    path: &Expr,
    locals: &[(Symbol, Expr)],
    dyn_locals: &[(Expr, Expr)],
    prepare: impl Fn(&Expr) -> Expr,
    ctx: &Ctx,
) -> Option<(Vec<Expr>, Expr)> {
    let (texts, values) = dynamic_path_parts(path)?;
    let candidates = dynamic_partial_candidates(path, &ctx.resource_dir, &ctx.partials.paths);
    if candidates.is_empty() {
        return None;
    }
    let n = ctx.temps.get();
    ctx.temps.set(n + 1);
    let kinds: Vec<Symbol> = (0..values.len())
        .map(|i| fresh_local(&if i == 0 { format!("__kind{n}") } else { format!("__kind{n}_{i}") }, ctx))
        .collect();
    let built = fresh_local(&format!("__path{n}"), ctx);
    let part = fresh_local(&format!("__part{n}"), ctx);
    let assign = |name: &Symbol, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value })
    };
    // `texts` with each value in place, `before` and `after` around the
    // whole, and the text at `split` cut in two around `insert`.
    let interp = |before: &str, split: Option<(usize, usize, &str)>, after: &str| {
        let mut parts = Vec::new();
        let text = |t: &str, parts: &mut Vec<InterpPart>| {
            if t.is_empty() {
                return;
            }
            if let Some(InterpPart::Text { value }) = parts.last_mut() {
                value.push_str(t);
            } else {
                parts.push(InterpPart::Text { value: t.to_string() });
            }
        };
        text(before, &mut parts);
        for (i, t) in texts.iter().enumerate() {
            match split {
                Some((at, cut, insert)) if at == i => {
                    text(&t[..cut], &mut parts);
                    text(insert, &mut parts);
                    text(&t[cut..], &mut parts);
                }
                _ => text(t, &mut parts),
            }
            if let Some(kind) = kinds.get(i) {
                parts.push(InterpPart::Expr { expr: var_ref(kind.clone()) });
            }
        }
        text(after, &mut parts);
        Expr::new(Span::synthetic(), ExprNode::StringInterp { parts })
    };
    // Action View names the missing partial by its template path, the
    // file name with its underscore, under the directory a path with no
    // slash is looked up in. Exact while no value holds a slash.
    let missing = match texts.iter().enumerate().rev().find_map(|(i, t)| t.rfind('/').map(|at| (i, at + 1))) {
        Some((i, cut)) => interp("Missing partial ", Some((i, cut, "_")), ""),
        None => interp(&format!("Missing partial {}/_", ctx.resource_dir), None, ""),
    };
    let error = crate::lower::controller_to_library::rewrites::typed_exception_const(
        &["ActionView", "MissingTemplate"],
        Span::synthetic(),
    );
    let mut switch = Expr::new(
        Span::synthetic(),
        ExprNode::Raise { value: send(Some(error), "new", vec![missing], None, true) },
    );
    let mut stmts: Vec<Expr> = kinds.iter().zip(&values).map(|(kind, value)| assign(kind, prepare(value))).collect();
    stmts.push(assign(&built, interp("", None, "")));
    let mut dyn_vars = Vec::new();
    for (j, (key, value)) in dyn_locals.iter().enumerate() {
        let (k, v) = (fresh_local(&format!("jb_lkey{n}_{j}"), ctx), fresh_local(&format!("jb_lval{n}_{j}"), ctx));
        stmts.push(assign(&k, send(Some(key.clone()), "to_s", Vec::new(), None, false)));
        stmts.push(assign(&v, value.clone()));
        dyn_vars.push((k, v));
    }
    // Ruby evaluates the literal locals before `partial!` runs, so before
    // the path is looked up, in source order: each value is bound here,
    // ahead of the switch and its `MissingTemplate`, a plain read too, as
    // a later value may assign the variable it reads. They follow the
    // run-time keys, which `dynamic_partial_locals` only takes first.
    let mut bound: Vec<(Symbol, Expr)> = Vec::new();
    for (i, (name, value)) in locals.iter().enumerate() {
        if matches!(&*value.node, ExprNode::Lit { .. }) {
            bound.push((name.clone(), value.clone()));
        } else {
            let temp = fresh_local(&format!("jb_lit{n}_{i}"), ctx);
            stmts.push(assign(&temp, value.clone()));
            bound.push((name.clone(), var_ref(temp)));
        }
    }
    for candidate in candidates.iter().rev() {
        let (mut bind, call) = partial_call_with(candidate, bound.clone(), &dyn_vars, n, ctx);
        bind.push(assign(&part, call));
        switch = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: send(Some(var_ref(built.clone())), "==", vec![lit_str(candidate.clone())], None, false),
                then_branch: seq(bind),
                else_branch: switch,
            },
        );
    }
    stmts.push(assign(&part, lit_str(String::new())));
    stmts.push(switch);
    Some((stmts, var_ref(part)))
}

fn emit_partial_call(partial_path: &str, locals: Vec<(Symbol, Expr)>, ctx: &Ctx) -> Vec<Expr> {
    vec![io_append_call(&ctx.accumulator, partial_call(partial_path, locals, ctx))]
}

/// `Views::<Module>.<p>_json(…)` for a render of `partial_path` with
/// `locals`. The lowered partial takes one positional parameter per
/// local its callers bind (`PartialParams`), so the call passes each
/// parameter the value this call binds under that name, and `nil` for
/// a local only other callers pass: Rails would leave it unset, which
/// the partial reads through `local_assigns[:x]` as nil. An ivar the
/// partial reads is passed on from the caller, whose own closure made
/// it a parameter there too. A partial this app has no jbuilder
/// template for takes the values in call order.
fn partial_call(partial_path: &str, locals: Vec<(Symbol, Expr)>, ctx: &Ctx) -> Expr {
    partial_call_with(partial_path, locals, &[], 0, ctx).1
}

/// `partial_call`, with locals whose name is only known at run time:
/// each `(name, value)` pair of locals holds the name as a String. A
/// parameter no literal local binds takes the value of the last one
/// whose name is its own, else nil, through a local set by statements
/// ahead of the call:
///
///   __local0_widget = nil
///   __local0_widget = __lval0_0 if __lkey0_0 == "widget"
///
/// `n` keeps those locals apart from another call's.
fn partial_call_with(
    partial_path: &str,
    locals: Vec<(Symbol, Expr)>,
    dyn_locals: &[(Symbol, Symbol)],
    n: usize,
    ctx: &Ctx,
) -> (Vec<Expr>, Expr) {
    let (mod_path, method) = partial_target(partial_path, &ctx.resource_dir, &ctx.partials.stems);
    let key = partial_key(&mod_path, &method);
    let mut bind: Vec<Expr> = Vec::new();
    let args: Vec<Expr> = match ctx.partials.params.get(&key) {
        Some(params) => {
            let ivars = ctx.partials.ivars.get(&key);
            let mut locals = locals;
            let binds = |k: &Symbol, p: &Symbol| crate::naming::safe_local(k.as_str()) == p.as_str();
            params
                .iter()
                .map(|p| {
                    // An ivar the partial reads: the caller's own
                    // parameter for it, which its closure gave it.
                    if let Some((iv, _)) = ivars.and_then(|ivs| ivs.iter().find(|(_, q)| q == p)) {
                        return var_ref(ctx.partials.ivar_param(ctx.partial_key.as_ref(), iv));
                    }
                    // Not nil: with no local, the partial's bare name is a helper's or a `NameError`.
                    let unbound = ctx.partials.run_time.get(&key).and_then(|names| names.iter().find(|(_, q)| q == p)).map(
                        |(name, _)| {
                            // Not the bare name where it is a local here, which the partial does not see.
                            let recv = ctx.own_locals.contains(p).then(|| Expr::new(Span::synthetic(), ExprNode::SelfRef));
                            send(recv, name.as_str(), Vec::new(), None, false)
                        },
                    );
                    match locals.iter().position(|(k, _)| binds(k, p)) {
                        Some(i) => locals.remove(i).1,
                        None if dyn_locals.is_empty() => unbound.unwrap_or_else(nil_lit),
                        None => {
                            let local = fresh_local(&format!("jb_local{n}_{p}"), ctx);
                            let assign = |value: Expr| {
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Assign { target: LValue::Var { id: VarId(0), name: local.clone() }, value },
                                )
                            };
                            // The name a caller passes for this parameter:
                            // `class` for `class_` (`safe_local`).
                            let raw = p
                                .as_str()
                                .strip_suffix('_')
                                .filter(|r| crate::naming::safe_local(r) == p.as_str())
                                .unwrap_or(p.as_str())
                                .to_string();
                            let given = |k: &Symbol, v: &Symbol, otherwise: Expr| {
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::If {
                                        cond: send(Some(var_ref(k.clone())), "==", vec![lit_str(raw.clone())], None, false),
                                        then_branch: assign(var_ref(v.clone())),
                                        else_branch: otherwise,
                                    },
                                )
                            };
                            match unbound {
                                Some(unbound) => {
                                    bind.push(dyn_locals.iter().fold(assign(unbound), |rest, (k, v)| given(k, v, rest)));
                                }
                                None => {
                                    bind.push(assign(nil_lit()));
                                    bind.extend(dyn_locals.iter().map(|(k, v)| given(k, v, seq(Vec::new()))));
                                }
                            }
                            var_ref(local)
                        }
                    }
                })
                .collect()
        }
        None => locals.into_iter().map(|(_, v)| v).collect(),
    };
    (bind, send(Some(const_path(&mod_path)), &format!("{method}_json"), args, None, true))
}

/// The contract between the app's jbuilder templates and the partials
/// they render, computed once from every template.
///
/// A partial's parameters (`params`, keyed by `partial_key`) are the
/// locals the app's jbuilder templates render it with, in first-seen
/// order — a `json.partial!` locals key, the `as:` of a collection or
/// one-record render, the record's own name for `json.partial!
/// @record` — then the `local_assigns[:x]` keys the partial reads that
/// no call passes, then the names it reads bare when a call passes it a
/// local under a run-time key (`run_time`), then the ivars of its
/// closure. Rails binds a partial's locals by those names, never by the
/// partial's file name, so two callers that pass different keys give
/// the partial one parameter per key, each caller passing nil for the
/// keys it does not. A partial no template renders by a recognized call
/// keeps the name convention (`infer_view_arg`) for its locals.
///
/// A partial reads its renderer's ivars, as every Rails view in the
/// request does. `closures` (keyed by view name) is each template's
/// own ivar reads and, transitively, those of every partial it
/// renders: an action template takes them all as parameters, which
/// the controller passes (`action_view_ivar_map` reads the same map),
/// and passes each partial the ones it reads (`ivars`).
///
/// A local and an ivar of one name are two values in Rails — `note`
/// is what the caller passed, `@note` the controller's — so they are
/// two parameters here. The ivar's is named after it (`note`) unless a
/// local of the partial already takes that name; then it is the
/// generated `__rh_ivar_note` (`_2`, `_3`, … past any name the partial
/// uses), its `@note` reads are rewritten to it, and every render
/// passes it on under the caller's own parameter for `@note`.
#[derive(Default)]
pub(crate) struct PartialParams {
    params: crate::det::HashMap<(String, String), Vec<Symbol>>,
    /// Each partial's ivar parameters: the ivar, then its parameter.
    ivars: crate::det::HashMap<(String, String), Vec<(Symbol, Symbol)>>,
    closures: crate::det::HashMap<Symbol, Vec<Symbol>>,
    /// The stem each partial's key and `<stem>_json` method go by.
    stems: PartialStems,
    /// The partials whose every render is a non-empty value: an object
    /// with a pair on every path, or an array. A render of any other
    /// partial may come out `{}`, which Jbuilder treats as BLANK.
    filled: crate::det::HashSet<(String, String)>,
    /// Every name each partial mentions as a local or a receiverless
    /// call (`collect_mentioned_names`): a local a call passes that is
    /// not among them is never read.
    names: crate::det::HashMap<(String, String), crate::det::HashSet<Symbol>>,
    run_time: crate::det::HashMap<(String, String), Vec<(Symbol, Symbol)>>,
    /// Every jbuilder partial's path (`jbuilder_partial_paths`), which a
    /// path built at run time is matched against.
    paths: Vec<String>,
}

impl PartialParams {
    /// The parameter a template reads `@ivar` through: a partial's
    /// own, else the ivar's name, as an action template takes it.
    fn ivar_param(&self, key: Option<&(String, String)>, ivar: &Symbol) -> Symbol {
        key.and_then(|k| self.ivars.get(k))
            .and_then(|ivs| ivs.iter().find(|(iv, _)| iv == ivar))
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| Symbol::from(crate::naming::safe_local(ivar.as_str())))
    }
}

fn partial_params(app: &App) -> PartialParams {
    let known_models: Vec<String> =
        app.models.iter().map(|m| m.name.0.as_str().to_string()).collect();
    let stems = PartialStems::of(&app.views);
    let views: Vec<&View> = app.views.iter().filter(|v| v.jbuilder && !v.analysis_only).collect();
    let edges = render_edges(&views, &app.models, &stems);
    let closures = ivar_closures(&views, &edges);
    let mut bound: crate::det::HashMap<(String, String), Vec<Symbol>> =
        crate::det::HashMap::default();
    for (_, sites) in &edges {
        for PartialSite { key, locals, .. } in sites {
            let entry = bound.entry(key.clone()).or_default();
            for (n, _) in locals {
                let n = Symbol::from(crate::naming::safe_local(n.as_str()));
                if !entry.contains(&n) {
                    entry.push(n);
                }
            }
        }
    }
    let mut out = PartialParams { closures, stems, paths: jbuilder_partial_paths(&views), ..Default::default() };
    let run_time = run_time_keyed_partials(&views, &out.stems, &out.paths);
    for v in &views {
        let (dir, base) = split_view_name(v.name.as_str());
        let Some(stem) = base.strip_prefix('_') else { continue };
        let (mod_path, method) = partial_target(&format!("{dir}/{stem}"), dir, &out.stems);
        let key = partial_key(&mod_path, &method);
        let mut names = bound.get(&key).cloned().unwrap_or_default();
        let mut optional = Vec::new();
        collect_local_assigns_keys(&v.body, &mut optional);
        for n in optional {
            let n = Symbol::from(crate::naming::safe_local(&n));
            if !names.contains(&n) {
                names.push(n);
            }
        }
        if run_time.contains(&key) {
            let mut read = Vec::new();
            for n in bare_local_reads(&v.body) {
                let param = Symbol::from(crate::naming::safe_local(n.as_str()));
                if !names.contains(&param) {
                    names.push(param.clone());
                    read.push((n, param));
                }
            }
            out.run_time.insert(key.clone(), read);
        }
        if names.is_empty() {
            let arg_name = infer_view_arg(stem, dir, true, &known_models);
            if !arg_name.is_empty() {
                names.push(Symbol::from(arg_name));
            }
        }
        let locals = names.len();
        let mut used = crate::det::HashSet::default();
        collect_local_names(&v.body, &mut used);
        used.extend(names.iter().cloned());
        let mut ivars = Vec::new();
        for iv in out.closures.get(&v.name).into_iter().flatten() {
            let own = Symbol::from(crate::naming::safe_local(iv.as_str()));
            let param = if names[..locals].contains(&own) {
                let base = format!("__rh_ivar_{own}");
                let fresh = std::iter::once(base.clone())
                    .chain((2u32..).map(|i| format!("{base}_{i}")))
                    .map(Symbol::from)
                    .find(|n| !used.contains(n))
                    .expect("an unused name");
                used.insert(fresh.clone());
                fresh
            } else {
                own
            };
            if !names.contains(&param) {
                names.push(param.clone());
            }
            ivars.push((iv.clone(), param));
        }
        let resolved = block_exit::resolve_next(&v.body);
        if template_always_filled(&flatten_cache_blocks(stmts_of(resolved.as_ref().unwrap_or(&v.body)))) {
            out.filled.insert(key.clone());
        }
        let mut mentioned = crate::det::HashSet::default();
        collect_mentioned_names(&v.body, &mut mentioned);
        out.names.insert(key.clone(), mentioned);
        out.params.insert(key.clone(), names);
        out.ivars.insert(key, ivars);
    }
    out
}

fn run_time_keyed_partials(views: &[&View], stems: &PartialStems, paths: &[String]) -> crate::det::HashSet<(String, String)> {
    fn walk(e: &Expr, visit: &mut dyn FnMut(&Expr)) {
        if let ExprNode::Send { recv: Some(recv), block: None, .. } = &*e.node {
            if is_json_receiver(recv) {
                if let JbStmt::PartialDynamic { path, dyn_locals, .. } = classify(e) {
                    if !dyn_locals.is_empty() {
                        visit(path);
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| walk(c, visit));
    }
    let mut out = crate::det::HashSet::default();
    for v in views {
        let (dir, _) = split_view_name(v.name.as_str());
        walk(&v.body, &mut |path| {
            for candidate in dynamic_partial_candidates(path, dir, paths) {
                let (mod_path, method) = partial_target(&candidate, dir, stems);
                out.insert(partial_key(&mod_path, &method));
            }
        });
    }
    out
}

fn bare_local_reads(body: &Expr) -> Vec<Symbol> {
    // Not parameters: a call would run them ahead of the partial, or the lowering reads them by name.
    const NOT_A_LOCAL: &[&str] = &[
        "abort", "binding", "caller", "exit", "fail", "gets", "json", "lambda", "local_assigns", "local_variables", "loop",
        "params", "proc", "puts", "raise", "rand", "sleep", "yield",
    ];
    fn walk(e: &Expr, reads: &mut Vec<Symbol>, own: &mut Vec<Symbol>) {
        match &*e.node {
            ExprNode::Send { recv: None, method, args, block: None, parenthesized: false } if args.is_empty() => {
                let name = method.as_str();
                let route = name.ends_with("_url") || name.ends_with("_path");
                if is_plain_method_name(name) && !name.ends_with(['?', '!']) && !route && !NOT_A_LOCAL.contains(&name) && !reads.contains(method) {
                    reads.push(method.clone());
                }
            }
            ExprNode::Var { name, .. } | ExprNode::Assign { target: LValue::Var { name, .. }, .. } => own.push(name.clone()),
            ExprNode::Defined { operand } => {
                if let ExprNode::Send { recv: None, method, .. } = &*operand.node {
                    own.push(method.clone());
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, reads, own));
    }
    let (mut reads, mut own) = (Vec::new(), Vec::new());
    walk(body, &mut reads, &mut own);
    reads.retain(|n| !own.contains(n));
    reads
}

// Not left as a call: the emitters would take it for the helper of that name.
fn bare_reads_to_locals(e: &mut Expr, names: &[(Symbol, Symbol)]) {
    if let ExprNode::Send { recv: None, method, args, block: None, parenthesized: false } = &*e.node {
        if let Some((_, param)) = names.iter().find(|(n, _)| args.is_empty() && n == method) {
            *e.node = ExprNode::Var { id: VarId(0), name: param.clone() };
            return;
        }
    }
    e.node.for_each_child_mut(&mut |c| bare_reads_to_locals(c, names));
}

/// Whether a template's every render is a non-empty value: a lone
/// `json.array!` (an array, even an empty one), or an object with a
/// pair on every path. Conservative: a partial or a block on another
/// call counts as possibly empty.
fn template_always_filled(stmts: &[&Expr]) -> bool {
    let mut dsl = stmts.iter().map(|s| classify(s)).filter(|c| !matches!(c, JbStmt::Local));
    if let (
        Some(JbStmt::ArrayPartial { .. } | JbStmt::ArrayBlock { .. } | JbStmt::ArrayExtract { .. }),
        None,
    ) = (dsl.next(), dsl.next())
    {
        return true;
    }
    sets_a_pair(stmts)
}

/// Whether every run of `stmts`, as an object's statements, sets a pair.
fn sets_a_pair(stmts: &[&Expr]) -> bool {
    stmts.iter().any(|s| match classify(s) {
        JbStmt::Extract { attrs, .. } => !attrs.is_empty(),
        JbStmt::Pair { .. } | JbStmt::PairPartial { .. } | JbStmt::PairBlock { .. } => true,
        JbStmt::Nested { body, .. } => sets_a_pair(&flatten_cache_blocks(stmts_of(body))),
        JbStmt::Cond { then_branch, else_branch, .. } => {
            sets_a_pair(&branch_stmts(then_branch)) && sets_a_pair(&branch_stmts(else_branch))
        }
        // The body's pairs, or a rescue's after them (`emit_guarded`).
        JbStmt::Guarded { body, rescues } => {
            sets_a_pair(&branch_stmts(body)) && rescues.iter().all(|r| sets_a_pair(&branch_stmts(&r.body)))
        }
        _ => false,
    })
}

/// Whether a render of `partial_path` from this template is always a
/// non-empty value (`PartialParams::filled`).
fn partial_always_filled(partial_path: &str, ctx: &Ctx) -> bool {
    let (mod_path, method) = partial_target(partial_path, &ctx.resource_dir, &ctx.partials.stems);
    ctx.partials.filled.contains(&partial_key(&mod_path, &method))
}

pub(crate) struct PartialSite {
    key: (String, String),
    pub(crate) target: Option<Symbol>,
    pub(crate) locals: Vec<(Symbol, crate::ty::Ty)>,
    pub(crate) binds_any_name: bool,
}

fn render_edges(
    views: &[&View],
    models: &[crate::dialect::Model],
    stems: &PartialStems,
) -> Vec<(Symbol, Vec<PartialSite>)> {
    let mut partial_views: crate::det::HashMap<(String, String), Symbol> =
        crate::det::HashMap::default();
    for v in views {
        let (dir, base) = split_view_name(v.name.as_str());
        if let Some(stem) = base.strip_prefix('_') {
            let (mod_path, method) = partial_target(&format!("{dir}/{stem}"), dir, stems);
            partial_views.insert(partial_key(&mod_path, &method), v.name.clone());
        }
    }
    let paths = jbuilder_partial_paths(views);
    views
        .iter()
        .map(|v| {
            let (dir, _) = split_view_name(v.name.as_str());
            let mut sites = Vec::new();
            let records = record_partial::record_sites(&v.body, models);
            collect_partial_sites(&v.body, dir, &records, stems, &paths, &Default::default(), &mut sites);
            for site in &mut sites {
                site.target = partial_views.get(&site.key).cloned();
            }
            (v.name.clone(), sites)
        })
        .collect()
}

/// Whether a template reads the request's `params` (a bare, receiverless
/// `params`). A view reads the params of the controller that renders
/// it, which the lowered controller holds as `@params`, so the template
/// takes it as one more ivar of its closure: the controller passes
/// `@params`, and each partial gets it from its renderer.
fn reads_request_params(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. }
        if method.as_str() == "params" && args.is_empty())
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || reads_request_params(c));
    found
}

/// Every bare `params` read in `e`, as the local `name`.
fn request_params_to_local(e: &mut Expr, name: &Symbol) {
    if matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. }
        if method.as_str() == "params" && args.is_empty())
    {
        *e.node = ExprNode::Var { id: VarId(0), name: name.clone() };
        return;
    }
    e.node.for_each_child_mut(&mut |c| request_params_to_local(c, name));
}

/// A template parameter's type: the request's params are a String-keyed
/// Hash (so `params[:q]` reads `"q"`, as in the controller), anything
/// else as its ivar name gives.
fn template_param_ty(name: &str, known_models: &[String]) -> crate::ty::Ty {
    if name == "params" {
        return crate::ty::Ty::Hash {
            key: std::sync::Arc::new(crate::ty::Ty::Str),
            value: std::sync::Arc::new(crate::ty::Ty::Class {
                id: ClassId(Symbol::from(crate::analyze::PARAM_VALUE)),
                args: vec![].into(),
            }),
        };
    }
    crate::lower::view_to_library::ivar_ty(name, known_models)
}

/// The ivar closure of every template: its own reads, in first-seen
/// order, then each rendered partial's closure, depth first. A render
/// cycle contributes what was found before it closed.
fn ivar_closures(
    views: &[&View],
    edges: &[(Symbol, Vec<PartialSite>)],
) -> crate::det::HashMap<Symbol, Vec<Symbol>> {
    use crate::det::{HashMap, HashSet};
    fn visit(
        name: &Symbol,
        bodies: &HashMap<Symbol, &Expr>,
        children: &HashMap<Symbol, Vec<Symbol>>,
        done: &mut HashMap<Symbol, Vec<Symbol>>,
        open: &mut HashSet<Symbol>,
    ) -> Vec<Symbol> {
        if let Some(c) = done.get(name) {
            return c.clone();
        }
        if !open.insert(name.clone()) {
            return Vec::new();
        }
        let mut out = bodies
            .get(name)
            .map(|b| crate::lower::view_to_library::view_read_ivars(b))
            .unwrap_or_default();
        let params = Symbol::from("params");
        if bodies.get(name).is_some_and(|b| reads_request_params(b)) && !out.contains(&params) {
            out.push(params);
        }
        for child in children.get(name).into_iter().flatten() {
            for iv in visit(child, bodies, children, done, open) {
                if !out.contains(&iv) {
                    out.push(iv);
                }
            }
        }
        open.remove(name);
        done.insert(name.clone(), out.clone());
        out
    }
    let bodies: HashMap<Symbol, &Expr> = views.iter().map(|v| (v.name.clone(), &v.body)).collect();
    let children: HashMap<Symbol, Vec<Symbol>> = edges
        .iter()
        .map(|(name, sites)| (name.clone(), sites.iter().filter_map(|s| s.target.clone()).collect()))
        .collect();
    let mut done = HashMap::default();
    for v in views {
        visit(&v.name, &bodies, &children, &mut done, &mut HashSet::default());
    }
    done
}

/// The jbuilder side of the view render graph, for the analyzer:
/// each jbuilder template's name with the names of the jbuilder
/// partials it renders, so a partial is typed with its renderers'
/// ivars as an ERB partial is.
pub(crate) fn jbuilder_render_edges(app: &App) -> Vec<(Symbol, Vec<Symbol>)> {
    jbuilder_partial_sites(&app.views, &app.models)
        .into_iter()
        .map(|(name, sites)| (name, sites.into_iter().filter_map(|s| s.target).collect()))
        .collect()
}

pub(crate) fn jbuilder_partial_sites(views: &[View], models: &[crate::dialect::Model]) -> Vec<(Symbol, Vec<PartialSite>)> {
    let stems = PartialStems::of(views);
    let views: Vec<&View> = views.iter().filter(|v| v.jbuilder && !v.analysis_only).collect();
    render_edges(&views, models, &stems)
}

/// Each jbuilder template's ivar closure, keyed by view name — the
/// parameters an action template takes and the controller passes.
pub(crate) fn jbuilder_ivar_closures(
    views: &[View],
    models: &[crate::dialect::Model],
) -> crate::det::HashMap<Symbol, Vec<Symbol>> {
    let stems = PartialStems::of(views);
    let views: Vec<&View> = views.iter().filter(|v| v.jbuilder && !v.analysis_only).collect();
    let edges = render_edges(&views, models, &stems);
    ivar_closures(&views, &edges)
}

/// Every name a template binds or reads as a local — variables (plain,
/// operator and multiple assignment targets, `rescue => e`, `Let`,
/// pattern captures), block parameters and block-locals, and the
/// receiverless reads a partial's locals are — so a generated
/// parameter name takes none of them. A `for` loop needs no arm: it
/// ingests as plain assignments around an `each`.
fn collect_local_names(e: &Expr, out: &mut crate::det::HashSet<Symbol>) {
    collect_names(e, true, out);
}

fn collect_names(e: &Expr, bare: bool, out: &mut crate::det::HashSet<Symbol>) {
    let mut patterns = Vec::new();
    match &*e.node {
        ExprNode::Var { name, .. }
        | ExprNode::Let { name, .. }
        | ExprNode::Assign { target: LValue::Var { name, .. }, .. }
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
        ExprNode::BeginRescue { rescues, .. } => {
            out.extend(rescues.iter().filter_map(|r| r.binding.clone()));
        }
        ExprNode::CaseMatch { arms, .. } => {
            for arm in arms {
                arm.pattern.bound_names(&mut patterns);
            }
        }
        ExprNode::MatchPredicate { pattern, .. } | ExprNode::MatchRequired { pattern, .. } => {
            pattern.bound_names(&mut patterns);
        }
        ExprNode::Send { recv: None, method, args, .. } if bare && args.is_empty() => {
            out.insert(method.clone());
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
            out.extend(params.iter().cloned());
            out.extend(rest_param.iter().cloned());
            out.extend(extra_params.iter().map(|p| p.name.clone()).filter(|n| !n.as_str().is_empty()));
            out.extend(block_param.iter().cloned());
            out.extend(block_locals.iter().cloned());
        }
        _ => {}
    }
    out.extend(patterns);
    e.node.for_each_child(&mut |c| collect_names(c, bare, out));
}

/// Every name `e` reads as a local or calls without a receiver, with
/// or without arguments: a local of that name would be read, or would
/// shadow the method, at any of them. A `READS_ANY_LOCAL` name called
/// on `self` (`self.binding`) counts too: it reads the same locals.
/// So does one reached by dispatch, with no receiver or on `self`:
/// `send(:binding)`, `public_send`/`__send__` alike, `method(:binding)`
/// (a Send, or a `MethodRef` as a block argument `&method(:binding)`),
/// and a `send` or `method` of a name that is not a literal, which may
/// be any of them.
fn collect_mentioned_names(e: &Expr, out: &mut crate::det::HashSet<Symbol>) {
    match &*e.node {
        ExprNode::Var { name, .. } | ExprNode::Send { recv: None, method: name, .. } => {
            out.insert(name.clone());
        }
        ExprNode::Send { recv: Some(recv), method, .. }
            if matches!(&*recv.node, ExprNode::SelfRef) && READS_ANY_LOCAL.contains(&method.as_str()) =>
        {
            out.insert(method.clone());
        }
        ExprNode::MethodRef { recv, name }
            if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                && READS_ANY_LOCAL.contains(&name.as_str()) =>
        {
            out.insert(name.clone());
        }
        _ => {}
    }
    if let ExprNode::Send { recv, method, args, .. } = &*e.node {
        let on_self = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
        let dispatch = matches!(method.as_str(), "send" | "public_send" | "__send__");
        if on_self && (dispatch || method.as_str() == "method") {
            let name = match args.first().map(|a| &*a.node) {
                Some(ExprNode::Lit { value: Literal::Sym { value } }) => Some(value.as_str()),
                Some(ExprNode::Lit { value: Literal::Str { value } }) => Some(value.as_str()),
                Some(ExprNode::Lit { .. }) => None,
                _ => {
                    out.extend(READS_ANY_LOCAL.iter().map(|n| Symbol::from(*n)));
                    None
                }
            };
            if let Some(name) = name.filter(|n| READS_ANY_LOCAL.contains(n)) {
                out.insert(Symbol::from(name));
            }
        }
    }
    e.node.for_each_child(&mut |c| collect_mentioned_names(c, out));
}

fn assigns_local(e: &Expr, name: &Symbol) -> bool {
    if matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name: n, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name: n, .. }, .. } if n == name) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || assigns_local(c, name));
    found
}

/// Every partial render in a jbuilder template, with the locals it
/// binds. Calls with a block are skipped (no partial call has one)
/// and walked into, so the collection blocks' own partial calls count.
// `elements`: analysis leaves a `json.items(col) do |x|` parameter untyped, so its type is not on the node.
fn collect_partial_sites(
    e: &Expr,
    dir: &str,
    records: &record_partial::RecordSites,
    stems: &PartialStems,
    paths: &[String],
    elements: &crate::det::HashMap<Symbol, crate::ty::Ty>,
    out: &mut Vec<PartialSite>,
) {
    let mut site = |path: &str, locals: Vec<(Symbol, crate::ty::Ty)>, binds_any_name: bool| {
        let (mod_path, method) = partial_target(path, dir, stems);
        out.push(PartialSite { key: partial_key(&mod_path, &method), target: None, locals, binds_any_name });
    };
    let type_of = |value: &Expr| match (&value.ty, &*value.node) {
        (Some(ty), _) if !ty.is_unknown() => ty.clone(),
        (_, ExprNode::Var { name, .. }) => elements.get(name).cloned().unwrap_or(crate::ty::Ty::Untyped),
        _ => crate::ty::Ty::Untyped,
    };
    let typed = |locals: Vec<(Symbol, &Expr)>| -> Vec<(Symbol, crate::ty::Ty)> {
        locals.into_iter().map(|(name, value)| (name, type_of(value))).collect()
    };
    if let ExprNode::Send { recv: Some(recv), block: None, .. } = &*e.node {
        if is_json_receiver(recv) {
            match classify(e) {
                JbStmt::Partial { partial_path, locals } => site(&partial_path, typed(locals), false),
                JbStmt::ArrayPartial { partial_path, item_var, collection, locals } => {
                    let element = type_of(collection).collection_elem().unwrap_or(crate::ty::Ty::Untyped);
                    let mut all = vec![(item_var, element)];
                    all.extend(typed(locals));
                    site(&partial_path, all, false);
                }
                JbStmt::PairPartial { partial_path, as_name, arg, locals, .. } => {
                    // Not the argument's own type: Jbuilder never renders the partial for nil, and renders a collection by element.
                    let ty = type_of(arg);
                    let one = ty.collection_elem().unwrap_or_else(|| ty.peel_nilable().clone());
                    let mut all = vec![(as_name, one)];
                    all.extend(typed(locals));
                    site(&partial_path, all, false);
                }
                // Only the record is bound: the literal locals are passed
                // only to partials that never read them.
                JbStmt::PartialRecord { arg, as_name, .. } => {
                    for (path, local, model) in record_partial_path(arg, as_name.as_ref(), dir, records).map(|r| r.branches).unwrap_or_default() {
                        let record = crate::ty::Ty::Class { id: ClassId(Symbol::from(model.as_str())), args: vec![].into() };
                        site(&path, vec![(local, record)], false);
                    }
                }
                // Each partial the path may name is rendered with the
                // call's locals.
                JbStmt::PartialDynamic { path, locals, dyn_locals } => {
                    let locals = typed(locals);
                    for candidate in dynamic_partial_candidates(path, dir, paths) {
                        site(&candidate, locals.clone(), !dyn_locals.is_empty());
                    }
                }
                _ => {}
            }
        }
    }
    if let ExprNode::Send { recv, args, block: Some(block), .. } = &*e.node
        && let ExprNode::Lambda { params, body, .. } = &*block.node
    {
        let mut inner = elements.clone();
        for param in params {
            inner.remove(param);
        }
        if let ([param], Some(collection)) = (params.as_slice(), args.first())
            && recv.as_ref().is_some_and(is_json_receiver)
            && let Some(element) = type_of(collection).collection_elem()
            // Not for a parameter the block assigns: a later read is no longer the element.
            && !assigns_local(body, param)
        {
            inner.insert(param.clone(), element);
        }
        for child in recv.iter().chain(args) {
            collect_partial_sites(child, dir, records, stems, paths, elements, out);
        }
        collect_partial_sites(body, dir, records, stems, paths, &inner, out);
        return;
    }
    e.node.for_each_child(&mut |c| collect_partial_sites(c, dir, records, stems, paths, elements, out));
}

/// The `local_assigns[:x]` keys a template reads, in first-seen order.
fn collect_local_assigns_keys(e: &Expr, out: &mut Vec<String>) {
    if let Some(k) = crate::lower::view_to_library::local_assigns_key(e) {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    e.node.for_each_child(&mut |c| collect_local_assigns_keys(c, out));
}

/// The `PartialParams` key of a partial: its module path and method
/// base, as `partial_target` resolves them.
fn partial_key(mod_path: &[Symbol], method: &str) -> (String, String) {
    let module = mod_path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    (module, method.to_string())
}

/// Resolve a Jbuilder partial path to (module-path, base-method-name).
/// `"articles/article"` → (["Views","Articles"], "article")
/// `"article"` (no slash) → (["Views","<current-dir-camel>"], "article")
/// The base is the stem `stems` gives the partial.
fn partial_target(path: &str, resource_dir: &str, stems: &PartialStems) -> (Vec<Symbol>, String) {
    let (dir, base) = match path.rsplit_once('/') {
        Some((d, b)) => (d.to_string(), b.to_string()),
        None => (resource_dir.to_string(), path.to_string()),
    };
    // `camelize_path`, not `camelize`: a NESTED partial dir carries a
    // slash (`autocompletable/users`) and the module it names is
    // `Views::Autocompletable::Users`. The plain camelizer left the
    // slash in, so the emitted call read `Views::Autocompletable/users
    // .user_json(user)` — which parses as DIVISION and dies on an
    // undefined `users`. Same helper the ERB view lowering's
    // `view_module_id` uses, so the two agree on where a nested view
    // module lives.
    let module_camel =
        crate::naming::camelize_path(&crate::naming::snake_case(&dir));
    let module_path: Vec<Symbol> = std::iter::once(Symbol::from("Views"))
        .chain(module_camel.split("::").map(Symbol::from))
        .collect();
    let base = stems.stem(&module_camel, &base);
    (module_path, base)
}

/// `h(x)` in a JSON template is a REAL escape, unlike its ERB twin.
///
/// The ERB walker UNWRAPS `h(...)` — the auto-escape wrapper it adds is
/// the same operation, and leaving both would double-escape. A JSON
/// value has no such wrapper: `JsonBuilder.encode_value` escapes for
/// JSON (quotes, backslashes, control characters) and not for HTML, so
/// dropping the `h` would ship `<script>` verbatim where Rails ships
/// `&lt;script&gt;`. campfire's autocomplete asserts exactly that on a
/// user whose name is `David <script>alert(123)</script>`.
///
/// Nested `h(h(x))` double-escapes, as it does in Rails.
///
/// `raw(x)` is `x.to_s`: Rails' `raw` is `x.to_s.html_safe`, and the
/// html_safe mark means nothing to JSON encoding (`raw(nil)` renders
/// `""`, not `null`). Left as a call, it reached a view module with no
/// `raw` (`undefined method 'raw'`). `h` leaves an html_safe String as
/// it is, so `h(raw(x))` is `x.to_s` too, unescaped.
///
/// Every value position is walked, inside Arrays, Hashes, conditionals
/// and blocks as well as call arguments.
fn rewrite_h_escape(e: &Expr) -> Expr {
    let mut out = e.clone();
    rewrite_h_escape_in_place(&mut out);
    unmark_raw_string(&mut out);
    out
}

fn rewrite_h_escape_in_place(e: &mut Expr) {
    e.node.for_each_child_mut(&mut rewrite_h_escape_in_place);
    // A marked child has now been seen by its parent (this node), and
    // only an `h` reads the mark: from here on it is Ruby's `to_s`.
    let h_of_raw = matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. }
        if method.as_str() == "h" && args.len() == 1 && is_raw_string(&args[0]));
    if !h_of_raw {
        e.node.for_each_child_mut(&mut unmark_raw_string);
    }
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &mut *e.node else {
        return;
    };
    if args.len() != 1 {
        return;
    }
    match method.as_str() {
        // `h(raw(x))`: the argument is already the html_safe String
        // (lowered below to `x.to_s`, marked `RAW_STRING`), which `h`
        // returns unescaped.
        "h" if is_raw_string(&args[0]) => {
            let arg = args.remove(0);
            *e = arg;
        }
        "h" => {
            let arg = args.remove(0);
            let ty = e.ty.clone();
            *e.node = ExprNode::Send {
                recv: Some(Expr::new(
                    e.span,
                    ExprNode::Const {
                        path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")],
                    },
                )),
                method: Symbol::from("html_escape"),
                args: vec![arg],
                block: None,
                parenthesized: true,
            };
            e.ty = ty;
        }
        "raw" => {
            let arg = args.remove(0);
            let span = e.span;
            let mut to_s = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(arg),
                    method: Symbol::from(RAW_STRING),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
            to_s.ty = Some(crate::ty::Ty::Str);
            *e = to_s;
        }
        _ => {}
    }
}

fn unmark_raw_string(e: &mut Expr) {
    if let ExprNode::Send { method, args, .. } = &mut *e.node {
        if method.as_str() == RAW_STRING && args.is_empty() {
            *method = Symbol::from("to_s");
        }
    }
}

/// The method name `raw(x)` lowers to while its parent is still being
/// rewritten, so an enclosing `h(...)` can tell it from a `to_s` the
/// template wrote (which `h` does escape). Renamed to `to_s` when its
/// parent has been visited (or at the end, for the root).
const RAW_STRING: &str = "__rh_raw_to_s";

fn is_raw_string(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { method, args, .. }
        if method.as_str() == RAW_STRING && args.is_empty())
}

// ── route-helper rewrite for pair values ────────────────────────────

/// Rewrite bare `<x>_url(record, format: :fmt, ...)` calls into
/// `ActionView::ViewHelpers.url_for_path(RouteHelpers.<x>_path(record.id))`.
/// The runtime's `app/route_helpers.rb` (generated by `routes_to_library`)
/// exposes `_path` helpers only; `url_for_path` adds the host half
/// where the runtime knows it. The ruby family answers Rails' absolute
/// `http://host/articles/1.json` (`view_helpers_ext.rb`, over
/// `Rails.application.request_url_protocol` / `.request_url_host`). The strict targets carry
/// no request into a view and answer the path, which is what this
/// rewrite rendered everywhere before.
///
/// A `format: :<sym>` kwarg appends `.<sym>` to the path, so JSON
/// templates emit the `…/articles/1.json` self-link shape Rails
/// produces. Other kwargs still drop on the floor.
fn rewrite_route_helpers(e: &Expr, ctx: &Ctx) -> Expr {
    let new_node = match &*e.node {
        ExprNode::Send {
            recv: None,
            method,
            args,
            block,
            parenthesized,
        } if method.as_str().ends_with("_url") => {
            let stem = &method.as_str()[..method.as_str().len() - 4];
            let path_name = format!("{stem}_path");
            let format_sym: Option<Symbol> = args.iter().find_map(|a| {
                if let ExprNode::Hash { kwargs: true, entries } = &*a.node {
                    hash_get_symbol(entries, "format")
                } else {
                    None
                }
            });
            let path_args: Vec<Expr> = args
                .iter()
                .filter(|a| !matches!(&*a.node, ExprNode::Hash { kwargs: true, .. }))
                .map(|a| rewrite_path_arg_local(a, stem, ctx))
                .collect();
            let path_call = send(
                Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const {
                        path: vec![Symbol::from("RouteHelpers")],
                    },
                )),
                &path_name,
                path_args,
                block.clone(),
                *parenthesized,
            );
            let path = match format_sym {
                Some(fmt) => send(
                    Some(path_call),
                    "+",
                    vec![lit_str(format!(".{}", fmt.as_str()))],
                    None,
                    false,
                ),
                None => path_call,
            };
            return send(
                Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const {
                        path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")],
                    },
                )),
                "url_for_path",
                vec![path],
                None,
                true,
            );
        }
        ExprNode::Send {
            recv,
            method,
            args,
            block,
            parenthesized,
        } => ExprNode::Send {
            recv: recv.as_ref().map(|r| rewrite_route_helpers(r, ctx)),
            method: method.clone(),
            args: args.iter().map(|a| rewrite_route_helpers(a, ctx)).collect(),
            block: block.as_ref().map(|b| rewrite_route_helpers(b, ctx)),
            parenthesized: *parenthesized,
        },
        other => other.clone(),
    };
    let mut out = Expr::new(e.span, new_node);
    // The same send, rebuilt: keep a grounded `iso8601`'s flag and hints
    // (such as `MutableStringLiteral` on `+"a"`), as `rewrite_ivars_to_locals` does.
    out.decisions |= e.decisions & crate::expr::GROUNDED_TIME_FORMAT;
    out.set_hint(*e.hint());
    out
}

/// Route-helper positional args want `record.id` instead of bare
/// `record` — Rails accepts either, but `RouteHelpers.article_path`
/// takes an Integer. Bare Var/Send-no-args of a presumed local rewrite
/// to `<local>.id`; anything else passes through unchanged.
/// The positional argument of a rewritten `<x>_url(…)` call.
///
/// A resource member helper is typed for the `:id` SEGMENT
/// (`article_path(Integer id)`), so a bare record local becomes
/// `record.id`. A `direct` helper is not: its body is the block the app
/// wrote, and campfire's `direct :fresh_user_avatar do |user, options|`
/// reads `user.avatar_token` and `user.updated_at` off it. Handing that
/// one an Integer is `undefined method 'updated_at' for an instance of
/// Integer` — at RENDER time, in a template that compiled fine.
fn rewrite_path_arg_local(arg: &Expr, stem: &str, ctx: &Ctx) -> Expr {
    if ctx.direct_helpers.contains(stem) {
        return arg.clone();
    }
    let name = match &*arg.node {
        ExprNode::Var { name, .. } => Some(name.clone()),
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } if args.is_empty() => Some(method.clone()),
        _ => None,
    };
    // `to_param` for a model that defines its own, as Rails fills the segment.
    let param = |model: &str| if ctx.own_to_param.contains(model) { "to_param" } else { "id" };
    if let Some(n) = name {
        let model = crate::naming::singularize_camelize(n.as_str());
        return send(Some(var_ref(n)), param(&model), Vec::new(), None, false);
    }
    // An ATTRIBUTE CHAIN whose last reader names a model —
    // `boost.message`, `boost.message.room`. Same record-standing-where-
    // an-id-belongs case the bare local above covers, one link further
    // out: campfire's boost partial writes
    // `room_message_url(boost.message.room, boost.message)`, and both
    // arguments reached the helper whole, so every boost's `url` read
    // `/rooms/#<Room:0x…>/messages/#<Message:0x…>`.
    //
    // The model list is what keeps this from being a blind projection:
    // `users(:david).bot_key` and `message.room_id` both end in a
    // reader too, and neither names a model.
    if let ExprNode::Send { recv: Some(_), method, args, block: None, .. } = &*arg.node {
        let model = crate::naming::singularize_camelize(method.as_str());
        if args.is_empty() && method.as_str() != "id" && ctx.models.contains(&model) {
            return send(Some(arg.clone()), param(&model), Vec::new(), None, false);
        }
    }
    arg.clone()
}

// ── IR constructors (private; mirror view_to_library's helpers) ─────

fn assign_accumulator_string_new(name: &str) -> Expr {
    let string_const = Expr::new(
        Span::synthetic(),
        ExprNode::Const {
            path: vec![Symbol::from("String")],
        },
    );
    let new_call = send(Some(string_const), "new", Vec::new(), None, false);
    let mut e = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var {
                id: VarId(0),
                name: Symbol::from(name),
            },
            value: new_call,
        },
    );
    e.set_hint(Some(IrHint::StringBuilderInit));
    e
}

fn io_append_lit(accumulator: &str, s: &str) -> Expr {
    let recv = var_ref(Symbol::from(accumulator));
    let mut e = send(Some(recv), "<<", vec![lit_str(s.to_string())], None, false);
    e.set_hint(Some(IrHint::StringBuilderAppend));
    e
}

fn io_append_call(accumulator: &str, call: Expr) -> Expr {
    let recv = var_ref(Symbol::from(accumulator));
    let mut e = send(Some(recv), "<<", vec![call], None, false);
    e.set_hint(Some(IrHint::StringBuilderAppend));
    e
}

fn json_builder_encode(value: Expr) -> Expr {
    json_builder_call("encode_value", value)
}

fn json_builder_call(method: &str, value: Expr) -> Expr {
    let recv = Expr::new(
        Span::synthetic(),
        ExprNode::Const {
            path: vec![Symbol::from("JsonBuilder")],
        },
    );
    send(Some(recv), method, vec![value], None, true)
}

/// The JSON value of `<obj>.<col>` for a temporal column, from its
/// `<col>_raw` storage reader.
///
/// * datetime / time: `JsonBuilder.encode_datetime(<obj>.<col>_raw)`,
///   the exact string→string reformat to `xmlschema(3)` (no float
///   sub-second hazards, no native parse→format round-trip per row).
/// * date: `JsonBuilder.encode_value(ActiveSupport.format_db_date(
///   ActiveSupport.parse_db_date(<obj>.<col>_raw)))` — the column's
///   own seam, as the model's `as_json` writer uses. A date has no
///   clock, so `encode_datetime` is the wrong primitive for it, and it
///   quoted the "" an unset nonnullable slot (or an adapter's NULL)
///   holds where Rails renders `null`.
///
/// `None` for any other column type.
fn temporal_column_json(obj: &Expr, col: &Symbol, ty: &crate::schema::ColumnType) -> Option<Expr> {
    use crate::schema::ColumnType;
    let raw = send(Some(obj.clone()), &format!("{}_raw", col.as_str()), Vec::new(), None, false);
    match ty {
        ColumnType::DateTime | ColumnType::Time => Some(json_builder_call("encode_datetime", raw)),
        ColumnType::Date => {
            let active_support = || {
                Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] })
            };
            let date = send(Some(active_support()), "parse_db_date", vec![raw], None, true);
            let text = send(Some(active_support()), "format_db_date", vec![date], None, true);
            Some(json_builder_encode(text))
        }
        ColumnType::Clock => Some(clock_json(raw)),
        _ => None,
    }
}

fn clock_json(value: Expr) -> Expr {
    let active_support = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] });
    json_builder_encode(send(Some(active_support), "json_clock", vec![value], None, true))
}

/// True when `obj` reads as the named local — either a bare `Var`
/// or a `Send` with no receiver, no args, no block (the bareword
/// shape Prism produces for partial-scope locals).
/// `<arg>.<temporal col>`, optionally under `.utc` / `.getutc` /
/// `.gmtime` — the (receiver, column) pair, when the column is one of
/// the template argument's datetime/date/time columns.
fn temporal_column_read(value: &Expr, ctx: &Ctx) -> Option<(Expr, Symbol)> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*value.node else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    let (obj, col) = if matches!(method.as_str(), "utc" | "getutc" | "gmtime") {
        let ExprNode::Send { recv: Some(obj), method: col, args, block: None, .. } = &*recv.node else {
            return None;
        };
        if !args.is_empty() {
            return None;
        }
        (obj, col)
    } else {
        (recv, method)
    };
    if !obj_is_named_local(obj, &ctx.arg_name) {
        return None;
    }
    let temporal = matches!(
        ctx.arg_columns.get(col),
        Some(crate::schema::ColumnType::DateTime)
            | Some(crate::schema::ColumnType::Date)
            | Some(crate::schema::ColumnType::Time)
            | Some(crate::schema::ColumnType::Clock)
    );
    temporal.then(|| (obj.clone(), col.clone()))
}

fn obj_is_named_local(obj: &Expr, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    match &*obj.node {
        ExprNode::Var { name: n, .. } => n.as_str() == name,
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } => args.is_empty() && method.as_str() == name,
        _ => false,
    }
}

/// The model the template's main positional arg is a record of, when
/// it resolves to a known model backed by a schema table. `None` for
/// layouts, index views (the arg is a collection, not a single record),
/// and any arg we can't tie back to a schema row.
fn model_for_arg(dir: &str, is_partial: bool, stem: &str, app: &App) -> Option<String> {
    // Index views' arg is the plural collection (`articles`), not a
    // single record. Per-row column lookups don't apply — the
    // extract! inside the partial handles those instead.
    if (!is_partial && stem == "index") || dir == "layouts" {
        return None;
    }
    let backed = |m: String| (!columns_for_model(&m, app).is_empty()).then_some(m);
    // A namespaced view directory (`api/v1/widgets`) names its record by
    // the last segment, as Rails' partial lookup does: the namespace is
    // the controller's. A namespaced model (`admin/widgets` for
    // `Admin::Widget`) is tried first.
    backed(crate::naming::singularize_camelize(dir)).or_else(|| {
        let (_, last) = dir.rsplit_once('/')?;
        backed(crate::naming::classify_path(dir)).or_else(|| backed(crate::naming::singularize_camelize(last)))
    })
}

/// Rails' `attributes` keys for `model_class`, in order: its table's
/// columns. `None` when the model declares an attribute the table lacks
/// (the attribute API adds it to `attributes`), or changes which columns
/// are attributes (`ignored_columns`, which Rails leaves out of
/// `attributes`, or `inheritance_column`): the same declarations
/// `as_json_record` does not read.
fn attribute_names(model_class: &str, app: &App) -> Option<Vec<String>> {
    use crate::lower::as_json_record::{ATTRIBUTE_MACROS, COLUMN_SETTERS};
    let model = app.models.iter().find(|m| m.name.0.as_str() == model_class)?;
    let changes_columns = model.body.iter().any(|item| match item {
        crate::dialect::ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
            ExprNode::Send { recv, method, .. } => {
                COLUMN_SETTERS.contains(&method.as_str())
                    || (recv.is_none() && ATTRIBUTE_MACROS.contains(&method.as_str()))
            }
            _ => false,
        },
        _ => false,
    });
    if changes_columns {
        return None;
    }
    let table = app.schema.tables.get(&model.table.0)?;
    let columns: Vec<String> = table.columns.iter().map(|c| c.name.as_str().to_string()).collect();
    if model.attributes.fields.keys().any(|k| !columns.iter().any(|c| c == k.as_str())) {
        return None;
    }
    Some(columns)
}

/// The `{column_name → ColumnType}` map of `model_class`'s table; empty
/// when the app has no such model or table.
fn columns_for_model(
    model_class: &str,
    app: &App,
) -> crate::det::HashMap<Symbol, crate::schema::ColumnType> {
    let mut out: crate::det::HashMap<Symbol, crate::schema::ColumnType> =
        crate::det::HashMap::default();
    let Some(model) = app.models.iter().find(|m| m.name.0.as_str() == model_class) else {
        return out;
    };
    let Some(table) = app.schema.tables.get(&model.table.0) else {
        return out;
    };
    for col in &table.columns {
        out.insert(col.name.clone(), col.col_type.clone());
    }
    out
}

fn const_path(path: &[Symbol]) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Const {
            path: path.to_vec(),
        },
    )
}

fn send(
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

fn lit_str(s: String) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Lit {
            value: Literal::Str { value: s },
        },
    )
}

fn nil_lit() -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Lit { value: Literal::Nil },
    )
}

fn var_ref(name: Symbol) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Var {
            id: VarId(0),
            name,
        },
    )
}

fn seq(exprs: Vec<Expr>) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Seq { exprs })
}

// ── ivar → local rewrite (shared shape with view_to_library) ────────

/// `@x` → `@<renames[x]>`, reads and writes, before the rewrite to
/// locals: a partial's ivar parameter whose name a local takes.
fn rename_ivars(e: &mut Expr, renames: &crate::det::HashMap<Symbol, Symbol>) {
    match &mut *e.node {
        ExprNode::Ivar { name } | ExprNode::Assign { target: LValue::Ivar { name }, .. } => {
            if let Some(to) = renames.get(name) {
                *name = to.clone();
            }
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| rename_ivars(c, renames));
}

fn rewrite_ivars_to_locals(expr: &Expr) -> Expr {
    let new_node = match &*expr.node {
        ExprNode::Ivar { name } => ExprNode::Var {
            id: VarId(0),
            name: name.clone(),
        },
        ExprNode::Assign {
            target: LValue::Ivar { name },
            value,
        } => ExprNode::Assign {
            target: LValue::Var {
                id: VarId(0),
                name: name.clone(),
            },
            value: rewrite_ivars_to_locals(value),
        },
        ExprNode::Assign { target, value } => ExprNode::Assign {
            target: rewrite_lvalue(target),
            value: rewrite_ivars_to_locals(value),
        },
        ExprNode::Send {
            recv,
            method,
            args,
            block,
            parenthesized,
        } => ExprNode::Send {
            recv: recv.as_ref().map(rewrite_ivars_to_locals),
            method: method.clone(),
            args: args.iter().map(rewrite_ivars_to_locals).collect(),
            block: block.as_ref().map(rewrite_ivars_to_locals),
            parenthesized: *parenthesized,
        },
        ExprNode::Seq { exprs } => ExprNode::Seq {
            exprs: exprs.iter().map(rewrite_ivars_to_locals).collect(),
        },
        ExprNode::If {
            cond,
            then_branch,
            else_branch,
        } => ExprNode::If {
            cond: rewrite_ivars_to_locals(cond),
            then_branch: rewrite_ivars_to_locals(then_branch),
            else_branch: rewrite_ivars_to_locals(else_branch),
        },
        ExprNode::BoolOp {
            op,
            surface,
            left,
            right,
        } => ExprNode::BoolOp {
            op: *op,
            surface: *surface,
            left: rewrite_ivars_to_locals(left),
            right: rewrite_ivars_to_locals(right),
        },
        ExprNode::Array { elements, style } => ExprNode::Array {
            elements: elements.iter().map(rewrite_ivars_to_locals).collect(),
            style: *style,
        },
        ExprNode::Hash { entries, kwargs } => ExprNode::Hash {
            entries: entries
                .iter()
                .map(|(k, v)| (rewrite_ivars_to_locals(k), rewrite_ivars_to_locals(v)))
                .collect(),
            kwargs: *kwargs,
        },
        ExprNode::Lambda { rest_param, extra_params,
            params,
            block_param,
            block_locals,
            body,
            block_style,
        } => ExprNode::Lambda { rest_param: rest_param.clone(), extra_params: extra_params.clone(),
            params: params.clone(),
            block_param: block_param.clone(),
            block_locals: block_locals.clone(),
            body: rewrite_ivars_to_locals(body),
            block_style: *block_style,
        },
        ExprNode::StringInterp { parts } => ExprNode::StringInterp {
            parts: parts
                .iter()
                .map(|p| match p {
                    InterpPart::Text { value } => InterpPart::Text {
                        value: value.clone(),
                    },
                    InterpPart::Expr { expr } => InterpPart::Expr {
                        expr: rewrite_ivars_to_locals(expr),
                    },
                })
                .collect(),
        },
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, implicit } => {
            ExprNode::BeginRescue {
                body: rewrite_ivars_to_locals(body),
                rescues: rescues
                    .iter()
                    .map(|r| RescueClause {
                        classes: r.classes.clone(),
                        binding: r.binding.clone(),
                        body: rewrite_ivars_to_locals(&r.body),
                    })
                    .collect(),
                else_branch: else_branch.as_deref().map(rewrite_ivars_to_locals).map(Box::new),
                ensure: ensure.as_deref().map(rewrite_ivars_to_locals).map(Box::new),
                implicit: *implicit,
            }
        }
        // `*@names` in a call's arguments (`json.extract!(r, *@names)`).
        ExprNode::Splat { value } => {
            let mut names = rewrite_ivars_to_locals(value);
            // `extract!(record, *@names)` turns on whether the value is a list or one name.
            names.ty = value.ty.clone();
            ExprNode::Splat { value: names }
        }
        ExprNode::OpAssign { target, op, value } => {
            ExprNode::OpAssign { target: rewrite_lvalue(target), op: *op, value: rewrite_ivars_to_locals(value) }
        }
        ExprNode::MultiAssign { targets, value } => {
            ExprNode::MultiAssign { targets: targets.iter().map(rewrite_lvalue).collect(), value: rewrite_ivars_to_locals(value) }
        }
        other => {
            let mut other = other.clone();
            other.for_each_child_mut(&mut |c| *c = rewrite_ivars_to_locals(c));
            other
        }
    };
    let mut out = Expr::new(expr.span, new_node);
    // A rebuilt send keeps the lowering's decisions and hints about it: a grounded
    // `iso8601` (`expr::GROUNDED_TIME_FORMAT`) whose receiver was an
    // ivar is now a parameter the emitter cannot type as a time, and
    // `IrHint::MutableStringLiteral` keeps `+"a"` unfrozen in frozen jbuilder views.
    out.decisions |= expr.decisions & crate::expr::GROUNDED_TIME_FORMAT;
    out.set_hint(*expr.hint());
    out
}

fn rewrite_lvalue(lv: &LValue) -> LValue {
    match lv {
        LValue::Var { id, name } => LValue::Var {
            id: *id,
            name: name.clone(),
        },
        LValue::Ivar { name } => LValue::Var {
            id: VarId(0),
            name: name.clone(),
        },
        LValue::Attr { recv, name } => LValue::Attr {
            recv: rewrite_ivars_to_locals(recv),
            name: name.clone(),
        },
        LValue::Index { recv, index } => LValue::Index {
            recv: rewrite_ivars_to_locals(recv),
            index: rewrite_ivars_to_locals(index),
        },
        LValue::Const { path } => LValue::Const { path: path.clone() },
    }
}

#[cfg(test)]
mod tests {
    use super::collect_local_names;
    use std::path::PathBuf;

    /// The names `collect_local_names` reserves in a jbuilder view.
    fn reserved(view: &str) -> crate::det::HashSet<String> {
        let files: crate::vfs::FileTree = [("app/views/widgets/index.json.jbuilder", view)]
            .iter()
            .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
            .collect();
        let app = crate::ingest::ingest_app_from_tree(files).expect("ingest");
        let v = app.views.iter().find(|v| v.name.as_str().ends_with("index")).expect("the view");
        let mut names = crate::det::HashSet::default();
        collect_local_names(&v.body, &mut names);
        names.into_iter().map(|n| n.as_str().to_string()).collect()
    }

    /// Every way a template writes a local reserves its name, not only
    /// a plain `=`: a checked `merge!` temporary of the same name would
    /// overwrite it.
    #[test]
    fn every_local_write_reserves_its_name() {
        let names = reserved(
            "op_or ||= 1\nop_and &&= 2\nop_add += 3\nmulti_a, (multi_b, *multi_c) = [1, [2, 3]]\n\
             begin\n  json.x 1\nrescue StandardError => rescued\n  json.y 2\nend\n\
             case json.z\nin { pat_key:, nested: [pat_bound, *pat_rest] } then 1\nend\n\
             [1].each { |blk_a, blk_opt = 1, *blk_rest, blk_kw:, **blk_kwrest| blk_a }\n\
             for for_var in [1] do end\n",
        );
        for want in [
            "op_or", "op_and", "op_add", "multi_a", "multi_b", "multi_c", "rescued", "pat_key", "pat_bound", "pat_rest",
            "blk_a", "blk_opt", "blk_rest", "blk_kw", "blk_kwrest", "for_var",
        ] {
            assert!(names.contains(want), "{want} not reserved: {names:?}");
        }
    }
}
