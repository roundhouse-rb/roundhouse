//! Ruby emitter: App → spinel-shape Ruby source files.
//!
//! Mirrors the Crystal emitter's structure: lowered IR (LibraryClass) is
//! the single input, and emission is uniform across Rails components
//! (models, controllers, views, routes, schema all flow through
//! `library::emit_library_class_decl`). No parsed-AST emit path —
//! per the convergence decision, source-equivalence round-trip is no
//! longer a goal; compile-equivalence via Spinel is. Cross-cutting
//! helpers live in `shared`; expression emission lives in `expr`.

use std::fmt::Write;
use std::path::PathBuf;

use super::EmittedFile;
use crate::App;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode};
use crate::lower::controller::body::FormatBreadth;

/// Canonical spinel test bootstrap. Single source of truth for what
/// the emitted spinel project's `test/test_helper.rb` should contain.
const SPINEL_TEST_HELPER: &str =
    include_str!("../../runtime/spinel/test/test_helper.rb");

pub(crate) mod class_paths;
pub(crate) mod expr;
mod decimal_columns;
mod frozen_literals;
mod inverse_seating;
mod library;
mod list_writes;
pub(crate) use view_helpers::{is_view_helper, is_view_helper_element, is_view_helper_markup};
mod par_render;
pub(crate) use library::{install_lookup_indexes, UserInputTrackingGuard};
pub(crate) use library::app_presents_time_zoned;
pub(crate) use library::zoneless_in_time_zone;
pub(crate) use library::is_time_zone_call;
pub(crate) use library::{models_class_body_call, replayed_class_body_calls};
mod rbs;
pub(crate) mod route_args;
mod record_reads;
/// Host-only, like the `project` tree passes that run it and whose RBS
/// declaration spans it shares; excluded from the wasm build.
#[cfg(not(target_arch = "wasm32"))]
pub mod reopen;
pub mod shake;
mod shared;
pub mod source_markers;
mod type_hints;
mod view_helpers;

/// Render a `Ty` to its RBS string form (`String`, `Array[Comment]`,
/// `Article`, `Integer?`). Re-exported for non-emit consumers — e.g. the
/// browser playground's inferred-type hovers (`wasm/src/lib.rs`).
pub use rbs::ty_to_rbs;

// External API: the historical surface kept for `tests/` and `bin/`.
pub use expr::emit_expr;

/// The `models/<stem>` anchor of the file a library class is emitted
/// into: its outermost enclosing app class's (`library::file_owner`).
pub(crate) fn library_file_owner(name: &str, app: &App) -> String {
    library::file_owner(name, app, &app.library_classes)
}

pub(crate) fn library_file_anchor(name: &str, app: &App) -> String {
    format!("models/{}", crate::naming::underscore(&library::file_owner(name, app, &app.library_classes)))
}

pub(crate) fn with_external_gem_namespaces<R>(
    namespaces: &std::collections::BTreeSet<String>,
    includes: std::collections::BTreeMap<String, Vec<String>>,
    f: impl FnOnce() -> R,
) -> R {
    expr::with_external_gem_namespaces(namespaces, includes, f)
}

/// Emit a single `MethodDef` as Ruby source (trailing newline included).
/// The signature and effects are not emitted — they belong to the RBS
/// sidecar, not to Ruby itself. Used by the runtime-extraction pipeline
/// to round-trip a typed standalone function back to Ruby source.
pub fn emit_method(m: &MethodDef) -> String {
    let prefix = match m.receiver {
        MethodReceiver::Instance => "",
        MethodReceiver::Class => "self.",
    };
    let mut ps: Vec<String> = m
        .params
        .iter()
        .map(|p| match (&p.default, p.keyword) {
            _ if p.forwarding => "...".to_string(),
            (Some(default), false) => {
                format!("{} = {}", p.name.as_str(), emit_default(default))
            }
            (Some(default), true) => {
                format!("{}: {}", p.name.as_str(), emit_default(default))
            }
            (None, true) if p.rest => format!("**{}", p.name.as_str()),
            (None, true) => format!("{}:", p.name.as_str()),
            (None, false) if p.rest => format!("*{}", p.name.as_str()),
            (None, false) => p.name.as_str().to_string(),
        })
        .collect();
    // The captured block param (`&block`) closes the list — methods that
    // pass their block on (`fetch(&block)`) need it named at the def site.
    if let Some(bp) = &m.block_param {
        ps.push(format!("&{}", bp.name.as_str()));
    }
    let params = if ps.is_empty() {
        String::new()
    } else {
        format!("({})", ps.join(", "))
    };
    let mut out = String::new();
    // The body's first statement: a Seq writes markers only between
    // its statements, so the first is named here.
    let first = match &*m.body.node {
        crate::expr::ExprNode::Seq { exprs } => exprs.first().unwrap_or(&m.body),
        _ => &m.body,
    };
    let body_marker = source_markers::marker_for(&first.span);
    // A marker ABOVE the def, so the def line never reports the previous
    // method's held position: Spinel names a --debug backtrace frame by
    // its def line (spinel#7658). A synthesized method has no name span;
    // its body's first statement stands in.
    if let Some(mk) = source_markers::marker_for(&m.name_span).or_else(|| body_marker.clone()) {
        writeln!(out, "{mk}").unwrap();
    }
    writeln!(out, "def {prefix}{}{}", m.name, params).unwrap();
    if let Some(mk) = body_marker {
        writeln!(out, "{mk}").unwrap();
    }
    let body_text = emit_expr(&m.body);
    fn emit_default(default: &crate::expr::Expr) -> String {
        // A command-call default (`raise "…"`, the dead_default
        // grounding) needs parens to close unambiguously inside the
        // parameter list.
        if matches!(&*default.node, crate::expr::ExprNode::Raise { .. }) {
            format!("({})", expr::emit_expr(default))
        } else if matches!(&*default.node, crate::expr::ExprNode::Seq { .. } | crate::expr::ExprNode::Assign { .. }) {
            // `name = (marker = true; nil)`: the statements, or an
            // assignment, stay one parenthesized expression.
            let src = expr::emit_expr(default);
            // Not kept as a statement: joined by `; `, a source marker's comment would swallow the rest of the signature.
            let stmts = src.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("#<SPINEL_SOURCE>"));
            format!("({})", stmts.collect::<Vec<_>>().join("; "))
        } else {
            expr::emit_arg(default)
        }
    }
    for line in body_text.lines() {
        if line.is_empty() {
            out.push('\n');
        } else {
            writeln!(out, "  {line}").unwrap();
        }
    }
    out.push_str("end\n");
    out
}

/// Emit library-shape Ruby — for transpiled-shape input where class
/// bodies contain explicit methods rather than Rails DSL calls.
/// Complementary to `emit`; skips Rails-app artifacts (controllers,
/// routes, views, fixtures, importmap, schema) and emits only one
/// `.rb` file per `LibraryClass`. Mirrors `typescript::emit_library`.
pub use library::record_rendered;
pub(crate) use library::app_uses_user_input_tracking;

pub fn emit_library(app: &App) -> Vec<EmittedFile> {
    library::emit_library_class_decls(app)
}

pub fn emit_library_for_target(app: &App, cruby: bool) -> Vec<EmittedFile> {
    library::emit_library_class_decls_for_target(app, cruby)
}

/// Swap façade-fated extras emits (Sponge) for their raising façades —
/// scaffold-base step; see `library::EXTRAS_FACADES`.
pub fn apply_extras_facades(files: &mut [(String, String)], app: &crate::App) {
    library::apply_extras_facades(files, app)
}

/// Restore the verbatim source-shape emit over the extras façades
/// (CRuby tree — the real stdlib is available there).
pub fn restore_extras_facades(files: &mut [(String, String)], app: &App) {
    library::restore_extras_facades(files, app)
}

/// Per-app `Rails::Application` reopen from the source
/// config/application.rb (see `App.rails_application`) — emitted to
/// `config/application.rb` so `Rails.application.read_only?` etc.
/// dispatch to the app's real config methods. The scaffold main.rb
/// requires it conditionally (same idiom as config/importmap.rb).
pub fn emit_rails_application(app: &App) -> Option<EmittedFile> {
    app.rails_application.as_ref().map(|lc| {
        let mut lc = lc.clone();
        // Ground `Rails.application.routes.url_helpers.<x>_url(host:,
        // protocol:)` (lobsters' root_url) — the routing internals
        // behind url_helpers aren't modeled, but the absolute URL is
        // just protocol + "://" + host + RouteHelpers.<x>_path.
        for m in lc.methods_mut() {
            library::rewrite_url_helpers_absolute(&mut m.body);
        }
        library::emit_library_class_decl(&lc, app, PathBuf::from("config/application.rb"))
    })
}

/// Lower each `app.models` entry through `model_to_library` and emit
/// the resulting `LibraryClass` as a Ruby source file. The output is
/// the universal post-lowering shape — explicit per-attr accessors,
/// explicit `validate` / `before_destroy` bodies, no Rails DSL.
///
/// Spinel is the natural validation target for the lowering pipeline:
/// the lowered IR shape *is* spinel-blog shape (per
/// `project_universal_post_lowering_ir.md`), so a Ruby render is the
/// shortest path from lowerer output to a runnable artifact. Use this
/// while accumulating lowerers; the per-target collapse decisions for
/// TS / Rust / etc. are deferred until enough lowerers exist for
/// natural groupings to surface.
/// Retype a model's synthesized `from_stmt(stmt)` class-method param to
/// `Untyped`. See the call site in `emit_lowered_models` for why this is
/// a ruby/spinel-only adapter (the stmt handle is a `void *` here, an
/// integer cursor on the strict targets).
fn relax_from_stmt_handle(lc: &mut LibraryClass) {
    for m in lc.methods_mut() {
        if m.name.as_str() == "from_stmt" && m.receiver == MethodReceiver::Class {
            if let Some(crate::ty::Ty::Fn(fn_ty)) = m.signature.as_mut() {
                let crate::ty::FnTy { params, .. } = &mut **fn_ty;
                if let Some(p) = params.first_mut() {
                    p.ty = crate::ty::Ty::Untyped.into();
                }
            }
        }
    }
}

/// Model IR before Ruby adaptation. Admission uses this same registry,
/// demand survey and body typer without rendering files or RBS.
pub(crate) fn materialize_models(
    app: &App,
    materialization: crate::lower::model_to_library::Materialization<'_>,
) -> (Vec<LibraryClass>, crate::lower::controller_to_library::params::ParamsSpecs) {
    materialize_models_with_param_binds(
        app,
        materialization,
        crate::build_target::BuildTarget::Ruby.param_binds_enabled(None),
        false,
    )
}

fn materialize_models_with_param_binds(
    app: &App,
    materialization: crate::lower::model_to_library::Materialization<'_>,
    param_binds: bool,
    cruby: bool,
) -> (Vec<LibraryClass>, crate::lower::controller_to_library::params::ParamsSpecs) {
    // Collect controller `permit(...)` declarations so the model lowerer
    // can synthesize `from_params(p: <Resource>Params)` factories sized
    // to the permitted-fields list. See `controller_to_library/params.rs`.
    let mut params_specs =
        crate::lower::controller_to_library::params::collect_specs(&app.controllers);
    // A permitted `has_one_attached` field is a FILE on the params
    // class; the model's `from_params` reads it as one.
    params_specs.mark_file_fields(&app.models);
    // The ruby family carries non-scalar permitted keys; the controller
    // side ledgers the ones it can't (`carry_nested`).
    params_specs.carry_nested(true, false);

    // Bulk lower so per-resource synthesized siblings (`<Model>Row`)
    // ride alongside the model class. Each returned `LibraryClass`
    // becomes one `app/models/<stem>.rb` file. *Params classes are
    // synthesized by the controller lowerer (separate emit path —
    // `emit_lowered_controllers`); we register them here as
    // synthesized siblings so model files that reference them
    // (`Article.from_params(...)` calls) get explicit requires.
    // Class methods a call site reaches through an association and whose
    // body QUERIES — `@room.messages.paged?`. `apply_scope_lowering`
    // below re-roots those on a threaded `__rel`, so the arel fold has
    // to be held back on them here or there is nothing left to re-root.
    // Same survey both passes read, for the same reason the survey
    // covers the App rather than a slice.
    let assoc_scopes = crate::lower::scope_chain::assoc_query_method_names(
        &crate::lower::scope_chain::survey_assoc_class_methods(
            app,
            &crate::lower::scope_chain::build_assoc_registry_for_app(app),
            &crate::lower::scope_chain::build_scope_registry(&app.models),
        )
        .0,
    );
    let relation_arg_slots = crate::lower::arel::collect_relation_arg_callee_slots(app);
    let lcs = crate::lower::model_to_library::lower_models_inner_with_ruby_values(
        &app.models,
        &app.schema,
        Vec::new(),
        &params_specs,
        &assoc_scopes,
        materialization,
        crate::lower::model_to_library::FinderInputs::Request,
        true,
        param_binds,
        crate::lower::model_to_library::ErrorsReaders::CreatedOnFirstRead,
        crate::lower::model_to_library::RuntimeRelation::Present,
        &crate::lower::view_to_library::PartialStems::of(&app.views),
        &crate::lower::model_to_library::hydration_keeps_defaults(app),
        &relation_arg_slots,
        cruby,
    ).0;
    (lcs, params_specs)
}

pub fn emit_lowered_models(app: &App) -> Vec<EmittedFile> {
    let _indexes = library::install_lookup_indexes(app);
    let _tracking = library::UserInputTrackingGuard::install(app);
    let (lcs, params_specs) = lowered_model_lcs(app);
    emit_model_classes(&lcs, app, &params_specs)
}

fn emit_lowered_models_with_param_binds_and_lcs(
    app: &App,
    param_binds: bool,
    cruby: bool,
) -> (Vec<EmittedFile>, Vec<LibraryClass>) {
    let _indexes = library::install_lookup_indexes(app);
    let _tracking = library::UserInputTrackingGuard::install(app);
    let (lcs, params_specs) = lowered_model_lcs_with_param_binds(app, param_binds, cruby);
    let files = emit_model_classes(&lcs, app, &params_specs);
    (files, lcs)
}

/// The model classes `emit_lowered_models` writes, before rendering.
/// Shared with `emit::futamura::routes`, which walks what is emitted.
pub(crate) fn lowered_model_lcs(
    app: &App,
) -> (Vec<LibraryClass>, crate::lower::controller_to_library::params::ParamsSpecs) {
    lowered_model_lcs_with_param_binds(
        app,
        crate::build_target::BuildTarget::Ruby.param_binds_enabled(None),
        false,
    )
}

fn lowered_model_lcs_with_param_binds(
    app: &App,
    param_binds: bool,
    cruby: bool,
) -> (Vec<LibraryClass>, crate::lower::controller_to_library::params::ParamsSpecs) {
    let (mut lcs, params_specs) = materialize_models_with_param_binds(
        app,
        crate::lower::model_to_library::Materialization::Emit,
        param_binds,
        cruby,
    );
    library::preserve_record_receiver_returns(&mut lcs, app);
    // The sqlite statement handle `Db.prepare` returns is a per-target
    // `Db` primitive: an integer cursor on most adapters (the shared
    // model lowerer's `Ty::Int` default), but an opaque FFI `void *` on
    // the spinel shim (`runtime/spinel/db.rb`). Relax the synthesized
    // `from_stmt(stmt)` param to `untyped` so the emitted `.rbs` doesn't
    // pin it to `Integer` — spinel infers the pointer from the
    // `Db.column_*(stmt, …)` FFI calls, and CRuby ignores the sig
    // entirely. Confined here, the only emitter whose `Db` hands back a
    // raw pointer; the strict targets keep `Ty::Int` (correct for their
    // integer-handle `Db`). See the toolchain-spinel `from_stmt` seam.
    for lc in &mut lcs {
        relax_from_stmt_handle(lc);
    }
    apply_model_lowering(&mut lcs, app);
    // Not after `record_reads`: it reads the row by the `Db` call each column is assigned from.
    decimal_columns::apply(&mut lcs, app);
    if cruby {
        let keeps_defaults = crate::lower::model_to_library::hydration_keeps_defaults(app);
        let keeps_defaults_hard = crate::lower::model_to_library::hydration_keeps_defaults_hard(app);
        record_reads::apply(&mut lcs, app, &app.library_classes, &keeps_defaults, &keeps_defaults_hard);
        widen_cruby_dirty_predicates(&mut lcs);
    }
    // Last: the passes above know a column's reader, writer and hydration by the ivar.
    crate::lower::model_to_library::late_defaults::guard_ivars(&mut lcs, app);
    (lcs, params_specs)
}

/// On CRuby, widen synthesized 0-arg dirty predicates (`will_save_change_to_<col>?`,
/// `<col>_changed?`, `saved_change_to_<col>?`, `<col>_previously_changed?`) so
/// Rails' optional `from:` and `to:` keyword filters work (`will_save_change_to_level?(to: "template")`).
fn widen_cruby_dirty_predicates(lcs: &mut [LibraryClass]) {
    use crate::dialect::{MethodReceiver, Param};
    use crate::expr::{Expr, ExprNode, Literal};
    use crate::ident::Symbol;
    use crate::span::Span;

    let unset_const = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Const {
                path: vec![
                    Symbol::from("ActiveRecord"),
                    Symbol::from("Base"),
                    Symbol::from("DIRTY_UNSET"),
                ],
            },
        )
    };
    let kw_param = |name: &str| Param {
        name: Symbol::from(name),
        default: Some(unset_const()),
        keyword: true,
        rest: false,
        forwarding: false,
        from_keyword: false,
        from_kwrest: false,
    };
    let kw_entry = |name: &str| {
        (
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } }),
            Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(name) }),
        )
    };

    for lc in lcs {
        for m in lc.methods_mut() {
            if m.receiver != MethodReceiver::Instance || !m.params.is_empty() {
                continue;
            }
            let target_helper: Option<(&str, String)> = match &*m.body.node {
                ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                    if matches!(&*r.node, ExprNode::SelfRef)
                        && method.as_str() == "attribute_changed?"
                        && args.len() == 1 =>
                {
                    if let ExprNode::Lit { value: Literal::Str { value } } = &*args[0].node {
                        Some(("attribute_changed?", value.clone()))
                    } else {
                        None
                    }
                }
                ExprNode::Send { recv: Some(operand), method: bang, args: bang_args, block: None, .. }
                    if bang.as_str() == "!" && bang_args.is_empty() =>
                {
                    if let ExprNode::Send { recv: Some(entry), method, args, block: None, .. } = &*operand.node
                        && method.as_str() == "nil?"
                        && args.is_empty()
                        && let ExprNode::Send { recv: Some(sc), method: idx, args: idx_args, block: None, .. } = &*entry.node
                        && idx.as_str() == "[]"
                        && idx_args.len() == 1
                        && let ExprNode::Lit { value: Literal::Str { value } } = &*idx_args[0].node
                        && let ExprNode::Send { recv: Some(sr), method: sc_m, args: sc_args, block: None, .. } = &*sc.node
                        && matches!(&*sr.node, ExprNode::SelfRef)
                        && sc_m.as_str() == "saved_changes"
                        && sc_args.is_empty()
                    {
                        Some(("saved_change_to_attribute?", value.clone()))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let Some((helper, col_name)) = target_helper else { continue };
            m.params = vec![kw_param("from"), kw_param("to")];
            m.body = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                    method: Symbol::from(helper),
                    args: vec![
                        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: col_name } }),
                        Expr::new(
                            Span::synthetic(),
                            ExprNode::Hash {
                                entries: vec![kw_entry("from"), kw_entry("to")],
                                kwargs: true,
                            },
                        ),
                    ],
                    block: None,
                    parenthesized: true,
                },
            );
        }
    }
}

/// The existing ordered Ruby IR producers, shared with accessor admission.
/// Keep their implementations in place: sharing does not require moving
/// unrelated controller, view and library transformations.
pub(crate) fn apply_model_lowering(mut lcs: &mut Vec<LibraryClass>, app: &App) {
    // Ruby-family scope lowering: synthesize model scope methods +
    // normalize scope chains before rendering (no-op for scope-free apps).
    library::apply_scope_lowering(&mut lcs, app);
    // has_many :through readers: rebuild the shared direct-fk reader as a
    // Relation join through the intermediate table (no-op when no
    // through-assoc resolves).
    library::apply_through_assoc_lowering(&mut lcs, app);
    // belongs_to autosave: an unsaved target assigned through the
    // writer is saved after validation and its id taken (no-op for
    // models with no belongs_to). Ruby-family only — see the pass.
    library::apply_belongs_to_autosave(&mut lcs, app);
    // CRuby has_one builders (`build_<x>`, `create_<x>`, `create_<x>!`,
    // `reload_<x>`), gated on `app.native_library_keywords`.
    library::apply_has_one_builders(lcs, app);
    // An STI row hydrates as its subclass (no-op for apps with no STI).
    library::apply_sti_hydration(&mut lcs, app);
    library::apply_loaded_row_seeds(lcs, app);
    // Rails' `reload` raises `ActiveRecord::RecordNotFound` when the row no
    // longer exists in the database (after finalizing the statement).
    library::apply_reload_not_found(&mut lcs, app);
    // belongs_to writers are synthesized by the shared model lowering
    // (lower::model_to_library::associations), alongside the readers.
    // App-helper resolution: bare `avatar_img(...)` → `ApplicationHelper.
    // avatar_img(...)` + helper modules become module-functions (no-op when
    // the app ships no non-empty helpers).
    library::apply_helper_lowering(&mut lcs, app);
    // A bare `<x>_path` that `apply_helper_lowering` did not claim and
    // the route table DOES answer is a route helper called somewhere
    // nothing qualifies — `rails_blob_path` in a `data:` hash, or in a
    // helper module that `delegate`s it. It gets the same
    // `RouteHelpers.` receiver every other call site gets.
    crate::lower::route_helper_receiver::qualify_lcs(&mut lcs, app);
    // A record handed to a path helper becomes its slug here, not
    // inside the helper (no-op unless a model overrides `to_param`).
    library::apply_route_param_lowering(&mut lcs, app);
    // A helper handed `raw(x)` retargets to a `_raw` clone in which
    // that argument's escaping comes off (no-op without such a site).
    library::apply_raw_helper_monomorphization(&mut lcs, app);
    // Dynamic `send(k)` → static `case` dispatch moved to the shared
    // post-analyze hook (`lower::apply_send_static_dispatch`) — hook
    // bodies arrive here already grounded, with duration-unit arms in
    // plural form for the duration lowering below.
    // `record.update!(k: v)` inlining moved to the shared post-analyze
    // hook (`lower::apply_update_kwargs_inline`) — hook bodies arrive
    // here already in writer-assign + save form.
    // `Time.current` and ActiveSupport durations (`70.days` →
    // `Duration.days(70)`) are grounded app-wide by the shared
    // post-analyze hook (`lower::apply_time_current_lowering`,
    // `lower::apply_duration_lowering`); only the view pipeline still
    // applies the emit-time copies.
    // Date/DateTime/Time column accessors coerce to/from real `Time`
    // (no-op for apps with no temporal columns).
    library::apply_datetime_lowering(&mut lcs, app);
    library::apply_rich_text_content_memo(&mut lcs);
    // `ActionText::RichText belongs_to :record, touch: true`: a saved
    // rich text touches the record it was read through.
    library::apply_rich_text_record_touch(&mut lcs, app);
    // has_secure_password (authenticate + plaintext accessors, bcrypt
    // contract) and typed_store virtual-attribute accessors are
    // synthesized by the shared model lowering
    // (`lower::secure_password`, `lower::typed_store`) — they arrive
    // here already present.
    // Boolean-column readers/predicates cast SQLite's 0/1 Integers
    // (0 is truthy in Ruby).
    library::apply_boolean_lowering(&mut lcs, app);
    // Typed-column writers cast what they are given (#1158).
    library::apply_typed_writer_cast_lowering(&mut lcs, app);
    library::parse_untyped_numericality_input(&mut lcs, app);
    // NULL fidelity: nullable columns hydrate to nil (not 0/"") and fk
    // 0-sentinel guards widen to accept nil (no-op for schemas with no
    // nullable columns). A string `blank?` already carries `(r || "")`
    // in the shared IR (`lower::blank`).
    library::apply_hydration_nil_lowering(&mut lcs, app);
    library::apply_time_format_lowering(&mut lcs, app);
    library::apply_dynamic_render_options_lowering(&mut lcs);
    // Runtime-Relation eager loading: per-model `preload_associations`
    // machinery + belongs_to reader cache guards, so `includes(...)`
    // on a runtime Relation executes as batched IN-loads instead of
    // N+1 lazy reads. Runs last so nothing reprocesses the synthesized
    // bodies (no-op unless the app mentions includes).
    library::apply_preload_lowering(&mut lcs, app);
    if !expr::spinel_app_emit_enabled() {
        library::apply_missing_join_lowering(&mut lcs, app);
    }
    // Runtime association join resolution: per-model `self._join_tail(assoc)`
    // from `scope_chain::build_assoc_registry`, so dynamic relations (e.g.
    // `accessible_boards.joins(:cards)`) resolve the exact same join SQL as
    // static chains.
    library::apply_join_tail_lowering(&mut lcs, app);
    // A belongs_to reader memoizes, and writing the foreign key or the
    // association invalidates it (no-op for models with no belongs_to). AFTER the
    // preload pass, which is what puts the `return @<name>_cache if
    // @<name>_loaded` guard on the reader — this pass memoizes into
    // that same cache and would have nothing to prepend itself to if it
    // ran first.
    library::apply_belongs_to_memoization(&mut lcs, app);
    // An association's loaded records hold their owner through its
    // inverse. AFTER the memoization above, whose cache the seat fills,
    // and the preload pass, whose setters it extends.
    inverse_seating::apply(&mut lcs, app);
    // A has_many `through:` a join is written by the join's rows. After the preload pass, whose caches it keeps.
    list_writes::apply(&mut lcs, app);
    // A partial `select`'s left-out column raises from its generated
    // reader. After every pass that rewrites a reader body by its shape.
    crate::lower::missing_attribute::apply(&mut lcs, app);
    crate::lower::readonly_attributes::apply(&mut lcs, app);
    // A has_many cache is made on first read rather than at construction,
    // and the constructor's `attrs = {}` default is one shared frozen Hash
    // (`lower::lazy_model_state`) — nine Arrays and a Hash per hydrated
    // User on campfire's room page, for records that only answer a name.
    // LAST, after every pass that reads or writes `@<assoc>_cache` by name.
    crate::lower::lazy_model_state::apply(&mut lcs, app);
    crate::lower::rooted_constants::root_shadowed(lcs, app);
}

fn emit_model_classes(
    lcs: &[LibraryClass],
    app: &App,
    params_specs: &crate::lower::controller_to_library::params::ParamsSpecs,
) -> Vec<EmittedFile> {
    // Synthesized siblings need explicit `require_relative` even when
    // they live in the same directory as their referencer — nothing else
    // in the require chain loads them. Build a (name, anchor) map from
    // every LC carrying an `origin` tag, plus the *Params classes that
    // controllers will synthesize separately.
    let mut synthesized: Vec<(String, String)> = lcs
        .iter()
        .filter(|lc| lc.origin.is_some())
        .map(|lc| {
            let name = lc.name.0.as_str().to_string();
            let anchor = class_paths::class_anchor(&name);
            (name, anchor)
        })
        .collect();
    for spec in params_specs.iter() {
        let name = spec.class_id.0.as_str().to_string();
        let anchor = class_paths::class_anchor(&name);
        synthesized.push((name, anchor));
    }

    let by_name: crate::det::HashMap<&str, &LibraryClass> = lcs.iter().map(|lc| (lc.name.0.as_str(), lc)).collect();
    let depth = |lc: &LibraryClass| {
        std::iter::successors(Some(lc), |lc| by_name.get(lc.parent.as_ref()?.0.as_str()).copied()).take(lcs.len()).count()
    };
    let mut ordered: Vec<&LibraryClass> = lcs.iter().collect();
    // Not the models' own order: `FooBar` and `Foo_Bar` share a file, where a superclass must come first.
    ordered.sort_by_cached_key(|lc| depth(lc));
    let files = ordered
        .into_iter()
        .flat_map(|lc| {
            let out_path = class_paths::class_rb(lc.name.0.as_str());
            library::emit_library_class_pair_with_models(
                lc,
                app,
                lcs,
                out_path,
                &synthesized,
            )
        })
        .collect();
    library::append_shared_paths(files)
}

/// Emit `config/schema.rb` in spinel-blog shape — a `Schema` module
/// with `def self.statements` returning the DDL list. Per-statement
/// (rather than one joined string) so adapters that don't support
/// multi-statement execution work too. Consumes the universal
/// `lower_schema_module_functions` output, sharing shape across
/// every target. An app without tables still gets the module, with an
/// empty statement list.
pub fn emit_lowered_schema(app: &App) -> EmittedFile {
    let funcs = crate::lower::lower_schema_module_functions(&app.schema);
    library::emit_module_file(&funcs, app, PathBuf::from("config/schema.rb"))
}

/// Pair variant of `emit_lowered_schema` — produces both `.rb` and
/// `.rbs`. Replaces `emit_lowered_schema` at call sites that want
/// the typed sidecar emitted alongside.
pub fn emit_lowered_schema_pair(app: &App) -> Vec<EmittedFile> {
    let funcs = crate::lower::lower_schema_module_functions(&app.schema);
    library::emit_module_file_pair(&funcs, app, PathBuf::from("config/schema.rb"))
}

/// `config/migrations.rb` (+ `.rbs`): the `Migrations` module whose `all`
/// lists each migration's version and statements, for the runtime's
/// `ActiveRecord::Migrator` (`db:migrate`, `db:prepare`).
pub fn emit_lowered_migrations_pair(app: &App) -> Vec<EmittedFile> {
    let funcs = crate::lower::lower_migrations_module_functions(app);
    library::emit_module_file_pair(&funcs, app, PathBuf::from("config/migrations.rb"))
}

/// Emit `config/routes.rb` in spinel-blog shape — a `RouteTable` module
/// `RouteTable` module exposing the dispatch data via class methods:
/// `RouteTable.table` returns the array of `{method:, pattern:,
/// controller:, action:}` hashes; `RouteTable.root` returns the
/// shorthand `root "c#a"` route (when present). Companion to
/// `emit_lowered_models` and `emit_lowered_schema` for the spinel
/// emit pipeline.
///
/// Method-form (rather than `Routes::TABLE` constant) shares shape
/// with the universal LibraryFunction emit consumed by every other
/// target. Same data shape as Importmap.pins / Schema.statements.
///
/// A small controller-requires header lives at the top of the file
/// because the Spinel runtime expects per-controller files to be
/// loaded by side effect when `config/routes.rb` is required from
/// `main.rb`. The body itself (the data) flows through the
/// universal walker.
pub fn emit_lowered_routes(app: &App) -> EmittedFile {
    emit_lowered_routes_for(app, false)
}

pub fn emit_lowered_routes_for(app: &App, cruby: bool) -> EmittedFile {
    let funcs = crate::lower::routes_to_library::lower_routes_to_guarded_dispatch_functions_for(app, cruby);
    let mut emitted = library::emit_module_file(
        &funcs,
        app,
        PathBuf::from("config/routes.rb"),
    );

    if cruby {
        let mut rack_sources: Vec<String> = Vec::new();
        for (r, _) in crate::lower::routes::flatten_routes_asking_guards_with(app, true) {
            if let Some(src) = r.rack_endpoint_source {
                if !rack_sources.contains(&src) {
                    rack_sources.push(src);
                }
            }
        }
        if !rack_sources.is_empty() {
            use std::fmt::Write;
            let mut block = String::from("\nmodule RouteTable\n  def self.rack_endpoint(action, env)\n    case action\n");
            for (i, src) in rack_sources.iter().enumerate() {
                writeln!(block, "    when :rack_{i} then ({src}).call(env)").unwrap();
            }
            block.push_str("    else [404, { \"Content-Type\" => \"text/plain\" }, [\"\"]]\n    end\n  end\nend\n");
            emitted.content.push_str(&block);
        }
    }

    // Prepend require_relative headers for application_controller and
    // each unique controller used by the route table — Spinel runtime
    // loads controllers via require chain rooted at config/routes.rb.
    let flat = crate::lower::routes::flatten_routes_reachable(app);
    let mut header = String::new();
    use std::fmt::Write;
    let mut seen: Vec<String> = vec!["application_controller".to_string()];
    // Only controllers the app actually DEFINES. Rails resolves a
    // controller lazily at dispatch, so a route naming one that does not
    // exist raises only when that path is requested; campfire routes
    // `resource :settings` inside `scope module: "rooms"` and ships no
    // `Rooms::SettingsController` at all. Requiring it eagerly turned
    // that dangling route into a hard failure for the WHOLE app — a
    // LoadError at boot on the ruby lane and a build abort on spinel.
    // Skipping it keeps Rails' laziness: the route still dispatches,
    // and it fails where Rails fails it.
    let defined: crate::det::HashSet<&str> =
        app.controllers.iter().map(|c| c.name.0.as_str()).collect();
    // The same holds for the base: a model-only app (an engine or library
    // app with no controllers) has no application_controller to require.
    if defined.contains("ApplicationController") {
        writeln!(
            header,
            "require_relative \"../app/controllers/application_controller\""
        )
        .unwrap();
    }
    for r in &flat {
        let class_name = r.controller.0.as_str();
        if !defined.contains(class_name) {
            continue;
        }
        let stem = crate::naming::underscore(class_name);
        if seen.contains(&stem) {
            continue;
        }
        seen.push(stem.clone());
        writeln!(header, "require_relative \"../app/controllers/{stem}\"").unwrap();
    }
    writeln!(header).unwrap();
    emitted.content = format!("{header}{}", emitted.content);
    emitted
}

/// Emit each controller in spinel-blog shape: a `process_action(action_name)`
/// dispatcher (synthesizing before-action filters as conditional calls
/// and case-dispatching to per-action methods) plus the public actions
/// and private filter targets as ordinary methods. Output is one
/// `app/controllers/<name>.rb` per non-synthesized class; tagged
/// synthesized siblings (`<Resource>Params` holders) route to
/// `app/models/<name>.rb` because they're plain holders, not request
/// handlers.
pub fn emit_lowered_controllers(app: &App) -> Vec<EmittedFile> {
    emit_lowered_controllers_with_param_binds(
        app,
        crate::build_target::BuildTarget::Ruby.param_binds_enabled(None),
        app.native_object_extend,
    )
}

fn emit_lowered_controllers_with_param_binds(app: &App, param_binds: bool, cruby: bool) -> Vec<EmittedFile> {
    emit_lowered_controllers_with_param_binds_and_lcs(app, param_binds, cruby).0
}

fn emit_lowered_controllers_with_param_binds_and_lcs(
    app: &App,
    param_binds: bool,
    cruby: bool,
) -> (Vec<EmittedFile>, Vec<LibraryClass>) {
    // RSS_ONLY: the spinel tree compiles these, so the inline-json arms
    // stay out — they reference the CRuby-overlay JsonRender and don't
    // type under the AOT compile (CI caught `render(JsonRender.encode
    // (...))` as sp_RbVal-vs-char* in articles_controller). The rss arm
    // reaches only the emitted `Views::<X>.rss` template and the shared
    // `Rails.cache.fetch_str`, both of which this tree already carries.
    let mut lcs = lower_controllers_for_spinel(app, FormatBreadth::RSS_ONLY, param_binds, cruby);
    library::apply_scope_lowering(&mut lcs, app);
    library::apply_helper_lowering(&mut lcs, app);
    // A record handed to a path helper becomes its slug here, not
    // inside the helper (no-op unless a model overrides `to_param`).
    library::apply_route_param_lowering(&mut lcs, app);
    // A helper handed `raw(x)` retargets to a `_raw` clone in which
    // that argument's escaping comes off (no-op without such a site).
    library::apply_raw_helper_monomorphization(&mut lcs, app);
    library::apply_time_format_lowering(&mut lcs, app);
    library::apply_dynamic_render_options_lowering(&mut lcs);
    // Layout wrap at render call sites — the seam where the @ivars a
    // layout reads are in scope. Converged with the CRuby tree
    // (emit_lowered_controllers_with_layout below): the scaffold
    // dispatch ships `controller.body` verbatim on every tree, and a
    // multi-param layout (lobsters takes its 12-14 ivar-derived
    // params) can only be called where those ivars live. No-op for
    // apps without an emitted Layouts/application view.
    library::apply_layout_lowering(&mut lcs, app, false);
    // A compact `class Gadget::WidgetsController` is emitted nested
    // (`module Gadget; class WidgetsController`), which would put
    // `Gadget::Util` in a bare `Util`'s scope; Ruby reads `::Util`.
    library::apply_constant_rooting(&mut lcs, app, library::RootingScope::AppAndRuntime);
    let files = emit_lowered_controllers_from_lcs(&lcs, app);
    (files, lcs)
}

/// CRuby/JRuby-tree variant: controllers with the layout wrap —
/// `render(Views::X.y(...))` → `render(Views::Layouts.application(
/// Views::X.y(...), @<ivar>…, @flash…))` — so a layout reading
/// controller ivars receives them. Pairs with the ruby_overlay main.rb
/// shipping `controller.body` verbatim. MUST NOT run on the plain
/// spinel target: its dispatch still wraps body-only, and wrapping in
/// both places renders the layout twice (the second pass reads
/// already-consumed content_for slots — CI caught the double wrap as
/// nil crashes in the spinel compare). The ruby/jruby project layers
/// re-emit controllers through this and dedupe last-wins over the
/// spinel-shape files.
pub fn emit_lowered_controllers_with_layout(app: &App) -> Vec<EmittedFile> {
    let lcs = lowered_controller_lcs_with_layout(app);
    emit_lowered_controllers_from_lcs(&lcs, app)
}

pub(crate) fn emit_lowered_controllers_with_layout_and_param_binds(
    app: &App, param_binds: bool,
) -> Vec<EmittedFile> {
    let lcs = lowered_controller_lcs_with_layout_and_param_binds(app, param_binds);
    emit_lowered_controllers_from_lcs(&lcs, app)
}

/// The controller classes `emit_lowered_controllers_with_layout`
/// writes, before rendering. Shared with `emit::futamura::routes`.
pub(crate) fn lowered_controller_lcs_with_layout(app: &App) -> Vec<LibraryClass> {
    lowered_controller_lcs_with_layout_and_param_binds(
        app,
        crate::build_target::BuildTarget::Ruby.param_binds_enabled(None),
    )
}

fn lowered_controller_lcs_with_layout_and_param_binds(app: &App, param_binds: bool) -> Vec<LibraryClass> {
    // FULL: the CRuby/JRuby trees ship the overlay (JsonRender) so the
    // widened respond_to arms all resolve; these files dedupe last-wins
    // over the spinel-shape ones. Controller-body `allow_browser` macros
    // also lower here (where `request.user_agent` is always available).
    let lowered_controllers = app.controllers.iter().any(|c| {
        c.body.iter().any(|item| matches!(
            item,
            crate::dialect::ControllerBodyItem::Unknown { expr, .. }
                if matches!(&*expr.node, crate::expr::ExprNode::Send { recv: None, method, .. } if method.as_str() == "allow_browser")
        ))
    }).then(|| {
        let mut cloned = app.controllers.clone();
        crate::ingest::allow_browser::lower_controller_allow_browser(&mut cloned);
        cloned
    });
    let controllers_slice = lowered_controllers.as_deref().unwrap_or(&app.controllers);
    let mut lcs = lower_controllers_for_spinel_slice(app, controllers_slice, FormatBreadth::FULL, param_binds, true);
    library::apply_scope_lowering(&mut lcs, app);
    library::apply_helper_lowering(&mut lcs, app);
    // A record handed to a path helper becomes its slug here, not
    // inside the helper (no-op unless a model overrides `to_param`).
    library::apply_route_param_lowering(&mut lcs, app);
    // A helper handed `raw(x)` retargets to a `_raw` clone in which
    // that argument's escaping comes off (no-op without such a site).
    library::apply_raw_helper_monomorphization(&mut lcs, app);
    library::apply_time_format_lowering(&mut lcs, app);
    library::apply_dynamic_render_options_lowering(&mut lcs);
    library::apply_layout_lowering(&mut lcs, app, true);
    // Same rooting as the spinel-shape controllers above.
    library::apply_constant_rooting(&mut lcs, app, library::RootingScope::AppAndRuntime);
    lcs
}

/// Bulk lower controllers in spinel-shape. Synthesized siblings
/// (`<Resource>Params`) ride alongside the controller classes in the
/// returned vec.
///
/// Lowers models first so the model `ClassInfo`s land in the
/// controller lowerer's registry as extras — the Arel pass needs
/// them to resolve `Article.includes(...).order(...)` chain
/// receivers to a TableRef.
fn lower_controllers_for_spinel(
    app: &App,
    format_breadth: FormatBreadth,
    param_binds: bool,
    cruby: bool,
) -> Vec<LibraryClass> {
    lower_controllers_for_spinel_slice(app, &app.controllers, format_breadth, param_binds, cruby)
}

fn lower_controllers_for_spinel_slice(
    app: &App,
    controllers: &[crate::dialect::Controller],
    format_breadth: FormatBreadth,
    param_binds: bool,
    cruby: bool,
) -> Vec<LibraryClass> {
    let resolver = app.const_resolver.for_sources(&app.sources);
    let finder_classes = crate::analyze::source_finder_classes(app, &resolver);
    // Use lower_models_with_registry (not lower_models_to_library_classes
    // + class_info_from_library_class) because the former returns
    // ClassInfo with `table` set — the Arel pass needs `info.table`
    // to map a Const recv to a TableRef when recognizing chains.
    let model_extras: Vec<(crate::ident::ClassId, crate::analyze::ClassInfo)> =
        crate::lower::model_to_library::request_finder_registry(&app.models, &app.schema, true)
            .iter()
            .map(|(id, info)| (id.clone(), info.clone()))
            .collect();
    // Association graph drives `includes(:assoc)` eager-load lowering
    // (issue #27) — without it the Arel pass drops includes and the
    // reader N+1s.
    let assocs = crate::lower::model_associations::compute_association_graph(app);
    // Route-reachability per controller: a public method is a routable
    // action (gets implicit render + process_action dispatch) only if a
    // route reaches it. Lets base-controller helper/filter methods keep
    // their return value instead of being clobbered by a synthesized render.
    let mut routed: crate::det::HashMap<
        crate::ident::ClassId,
        crate::det::HashSet<crate::ident::Symbol>,
    > = crate::det::HashMap::default();
    for r in crate::lower::routes::flatten_routes_reachable(app) {
        // A route to an action the controller inherits reaches the ancestor that defines it, which renders for it.
        let defines = |c: &crate::dialect::Controller| c.actions().any(|a| a.name == r.action);
        let mut at = app.controllers.iter().find(|c| c.name == r.controller);
        for _ in 0..32 {
            let Some(controller) = at.filter(|c| !defines(c)) else { break };
            at = controller.parent.as_ref().and_then(|parent| app.controllers.iter().find(|c| c.name == *parent));
        }
        if let Some(definer) = at {
            routed.entry(definer.name.clone()).or_default().insert(r.action.clone());
        }
        routed.entry(r.controller).or_default().insert(r.action);
    }
    let route_ids = crate::lower::routes::ruby_family_helper_id_segments(app);
    let relation_arg_slots = crate::lower::arel::collect_relation_arg_callee_slots(app);
    let mut lcs = crate::lower::controller_to_library::lower_controllers_with_arel_views_assocs_routes_and_relation_slots(
        controllers,
        model_extras,
        crate::lower::controller_to_library::LowerControllerOptions {
            ruby_read_values: true,
            carry_nested_params: true,
            preserve_nil_params_index: cruby || app.native_object_extend,
            param_binds,
            schema: Some(&app.schema),
            views: &app.views,
            library_classes: &app.library_classes,
            finder_classes: Some(&finder_classes),
            assocs: &assocs,
            routed_by_controller: Some(&routed),
            format_breadth,
            route_id_segments: Some(&route_ids),
            route_slugs: None,
            inferred_params: Some(&app.inferred_method_params),
            models: &app.models,
            wrap_parameters_by_default: app.wrap_parameters_by_default,
            concern_spliced_actions: Some(&app.concern_spliced_actions),
            // Not `has`: its railtie runs only where Bundler requires it.
            jbuilder_loaded: app.gem_lock.as_ref().map(|lock| lock.loads_in_production("jbuilder")),
            app_defines_fields: Some(crate::lower::view_to_library::app_defines_fields_helper(app)),
        },
        Some(&relation_arg_slots),
    );
    crate::lower::forgery_strategy::state_forgery_strategies(&mut lcs, &app.controllers);
    lcs
}

/// Render pre-lowered controller `LibraryClass`es to one
/// `app/controllers/<stem>.rb` per non-synthesized class plus
/// `app/models/<stem>.rb` for tagged synthesized siblings.
fn emit_lowered_controllers_from_lcs(
    lcs: &[LibraryClass],
    app: &App,
) -> Vec<EmittedFile> {
    let synthesized: Vec<(String, String)> = lcs
        .iter()
        .filter(|lc| lc.origin.is_some())
        .map(|lc| {
            let name = lc.name.0.as_str().to_string();
            let anchor = class_paths::class_anchor(&name);
            (name, anchor)
        })
        .collect();

    lcs.iter()
        .flat_map(|lc| {
            let file_stem = crate::naming::underscore(lc.name.0.as_str());
            let out_path = if lc.origin.is_some() {
                class_paths::class_rb(lc.name.0.as_str())
            } else {
                PathBuf::from(format!("app/controllers/{file_stem}.rb"))
            };
            let mut files = library::emit_library_class_pair_with_synthesized(
                lc,
                app,
                out_path,
                &synthesized,
            );
            // Sibling error-class declarations captured from the
            // controller's source file (`class LoginFailedError <
            // StandardError; end` before `class LoginController`) —
            // re-declared ahead of the controller class so the
            // actions' raise/rescue sites resolve.
            if lc.origin.is_none() {
                if let Some(ctrl) =
                    app.controllers.iter().find(|c| c.name == lc.name)
                {
                    if !ctrl.sibling_classes.is_empty() {
                        for f in files.iter_mut() {
                            if f.path.extension().is_some_and(|e| e == "rb") {
                                prepend_sibling_classes(
                                    &mut f.content,
                                    &ctrl.sibling_classes,
                                    lc.name.0.as_str(),
                                );
                            }
                        }
                    }
                }
            }
            files
        })
        .collect()
}

/// Insert `class <Name> < <Parent>; end` declaration lines directly
/// above the controller's own `class` line (mirroring where the source
/// file put them). No-op when the class line isn't found.
fn prepend_sibling_classes(
    content: &mut String,
    siblings: &[crate::dialect::SiblingClass],
    class_name: &str,
) {
    let marker = format!("class {class_name}");
    let Some(pos) = content.find(&marker) else { return };
    let mut decls = String::new();
    for sibling in siblings {
        decls.push_str(&format!(
            "class {} < {}; end\n",
            sibling.name.as_str(),
            sibling.parent.as_str()
        ));
    }
    decls.push('\n');
    content.insert_str(pos, &decls);
}

/// Lower each html-format `app.views` entry through `view_to_library`
/// and emit the resulting `LibraryClass` as a Ruby source file under
/// `app/views/<dir>/<base>.rb`. Output is the universal post-lowering
/// shape: a `Views::<Plural>` module with one `def self.<action>(args)`
/// per view, body in `io = String.new ; io << ViewHelpers.x(...) ; io`
/// form. See `project_universal_post_lowering_ir.md`.
///
/// json-format views (`*.json.jbuilder`) go through
/// `emit_lowered_jbuilder_views` — same shape, separate file per
/// template named `<base>_json.rb` to avoid colliding with the html
/// sibling. Both files reopen the same `Views::<Plural>` module.
pub fn emit_lowered_views(app: &App) -> Vec<EmittedFile> {
    let (html_views, lcs) = lowered_view_lcs(app);
    html_views
        .iter()
        .zip(lcs.iter())
        .flat_map(|(v, lc)| {
            let out_path = view_output_path(&crate::lower::view::view_output_stem(v));
            emit_view_pair(lc, app, out_path)
        })
        .collect()
}

/// Emit a view's `.rb`/`.rbs` pair with frozen static template strings.
///
/// When every string literal in the lowered view is proven safe (static
/// HTML/JSON chunks, compiler-synthesized strings, literals from sources that
/// already enable `# frozen_string_literal: true`, or arguments to proven
/// read-only runtime/stdlib helpers), emit `# frozen_string_literal: true` on
/// the `.rb` file so CRuby compiles bare literals to `putobject` with zero
/// per-request allocations.
///
/// When a non-frozen template contains user string literals that can escape
/// through variables, containers (`["a"].first << "b"`, `%w[a b]`, `{ k: "a" }`),
/// or arbitrary calls, omit the file-wide pragma so user expressions keep exact
/// Rails/Erubi mutable-literal semantics, and freeze only the proven-safe static
/// chunks and helper literals with `.freeze` (zero-allocation `opt_str_freeze`).
fn emit_view_pair(lc: &LibraryClass, app: &App, out_path: PathBuf) -> Vec<EmittedFile> {
    let (frozen_lc, has_escaping) = analyze_and_freeze_safe_view_literals(lc, app);
    let emit_lc = if has_escaping { &frozen_lc } else { lc };
    let mut pair = library::emit_library_class_pair(emit_lc, app, out_path);
    if !has_escaping {
        for file in &mut pair {
            if file.path.extension().and_then(|e| e.to_str()) == Some("rb") {
                file.content.insert_str(0, "# frozen_string_literal: true\n");
            }
        }
    }
    pair
}

fn analyze_and_freeze_safe_view_literals(lc: &LibraryClass, app: &App) -> (LibraryClass, bool) {
    let mut lc = lc.clone();
    let mut has_escaping = false;
    let mut frozen_cache = crate::det::HashMap::default();
    for m in lc.methods_mut() {
        for p in &mut m.params {
            if let Some(d) = &mut p.default {
                visit_view_literals(d, app, false, &mut has_escaping, &mut frozen_cache);
            }
        }
        visit_view_literals(&mut m.body, app, false, &mut has_escaping, &mut frozen_cache);
    }
    for init in lc.ran.variables_mut() {
        visit_view_literals(init, app, false, &mut has_escaping, &mut frozen_cache);
    }
    for call in lc.calls_mut() {
        visit_view_literals(call, app, false, &mut has_escaping, &mut frozen_cache);
    }
    for cd in &mut lc.conditional_definitions {
        visit_view_literals_in_cond_defs(cd, app, &mut has_escaping, &mut frozen_cache);
    }
    for (name, val) in lc.constants_mut() {
        if !name.as_str().starts_with("HOISTED_") {
            visit_view_literals(val, app, false, &mut has_escaping, &mut frozen_cache);
        }
    }
    (lc, has_escaping)
}

fn visit_view_literals_in_cond_defs(
    cd: &mut crate::dialect::ConditionalDefinitions,
    app: &App,
    has_escaping: &mut bool,
    frozen_cache: &mut crate::det::HashMap<crate::span::FileId, bool>,
) {
    for arm in &mut cd.arms {
        if let Some(cond) = &mut arm.condition {
            visit_view_literals(cond, app, false, has_escaping, frozen_cache);
        }
        for stmt in &mut arm.statements {
            visit_view_literals(stmt, app, false, has_escaping, frozen_cache);
        }
        for nested in &mut arm.nested {
            visit_view_literals_in_cond_defs(nested, app, has_escaping, frozen_cache);
        }
    }
}

/// Only plain Ruby view sources (`.jbuilder`, `.rb`, `.ruby`) honor a leading
/// `# frozen_string_literal: true` magic comment. Text templates (`.erb`,
/// `.haml`, `.slim`, etc.) render a leading `# frozen_string_literal: true`
/// line as output rather than a Ruby directive.
fn is_ruby_view_source_path(path: &str) -> bool {
    path.ends_with(".jbuilder") || path.ends_with(".rb") || path.ends_with(".ruby")
}

fn source_freezes_literals(
    app: &App,
    file: crate::span::FileId,
    frozen_cache: &mut crate::det::HashMap<crate::span::FileId, bool>,
) -> bool {
    if let Some(&cached) = frozen_cache.get(&file) {
        return cached;
    }
    let freezes = (file.0 as usize)
        .checked_sub(1)
        .and_then(|i| app.sources.get(i))
        .is_some_and(|f| {
            if !is_ruby_view_source_path(&f.path) {
                return false;
            }
            ruby_prism::parse(f.text.as_bytes()).frozen_string_literals()
        });
    frozen_cache.insert(file, freezes);
    freezes
}

fn recv_const_path_is(recv: &Option<Expr>, expected: &[&str]) -> bool {
    let Some(r) = recv else { return false };
    let ExprNode::Const { path } = &*r.node else { return false };
    let segs = if path.first().is_some_and(|s| s.as_str().is_empty()) {
        &path[1..]
    } else {
        &path[..]
    };
    segs.len() == expected.len() && segs.iter().zip(expected).all(|(a, b)| a.as_str() == *b)
}

fn is_safe_view_helper_method(method: &str) -> bool {
    matches!(
        method,
        "html_escape"
            | "h"
            | "erb_url_encode"
            | "escape_segment"
            | "escape_fragment"
            | "url_encode"
            | "builder_text"
            | "builder_attr"
            | "raw"
            | "safe_join"
            | "pluralize"
            | "number_to_human_size"
            | "number_with_delimiter"
            | "number_with_precision"
            | "number_to_currency"
            | "number_to_percentage"
            | "time_ago_in_words"
            | "distance_of_time_in_words"
            | "truncate"
            | "truncate_safe"
            | "simple_format"
            | "dom_id"
            | "dom_class"
            | "tag_open"
            | "tag_content"
            | "void_tag"
            | "content_tag"
            | "tag_attr"
            | "nested_tag_attr"
            | "link_to"
            | "link_to_if"
            | "link_to_unless"
            | "link_to_raw"
            | "mail_to"
            | "button_to"
            | "image_tag"
            | "favicon_link_tag"
            | "stylesheet_link_tag"
            | "javascript_include_tag"
            | "javascript_tag"
            | "asset_path"
            | "asset_url"
            | "stylesheet_href"
    )
}

fn is_options_hash_view_helper(method: &str) -> bool {
    matches!(
        method,
        "tag_open"
            | "tag_content"
            | "void_tag"
            | "content_tag"
            | "link_to"
            | "link_to_if"
            | "link_to_unless"
            | "link_to_raw"
            | "mail_to"
            | "button_to"
            | "image_tag"
            | "favicon_link_tag"
            | "stylesheet_link_tag"
            | "javascript_include_tag"
            | "javascript_tag"
            | "simple_format"
            | "truncate"
            | "truncate_safe"
    )
}

fn wrap_literal_freeze(expr: &mut Expr) {
    let span = expr.span;
    let ty = expr.ty.clone();
    let placeholder = Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil });
    let lit = std::mem::replace(expr, placeholder);
    let mut frozen = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(lit),
            method: crate::Symbol::from("freeze"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    );
    frozen.ty = ty;
    *expr = frozen;
}

fn visit_safe_helper_arg(
    arg: &mut Expr,
    app: &App,
    allow_options_hash: bool,
    has_escaping: &mut bool,
    frozen_cache: &mut crate::det::HashMap<crate::span::FileId, bool>,
) {
    if allow_options_hash && let ExprNode::Hash { entries, .. } = &mut *arg.node {
        for (k, v) in entries {
            if !matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } }) {
                visit_view_literals(k, app, false, has_escaping, frozen_cache);
            }
            visit_safe_helper_arg(v, app, true, has_escaping, frozen_cache);
        }
        return;
    }
    visit_view_literals(arg, app, true, has_escaping, frozen_cache);
}

fn visit_pattern_literals(
    pattern: &mut crate::expr::Pattern,
    app: &App,
    has_escaping: &mut bool,
    frozen_cache: &mut crate::det::HashMap<crate::span::FileId, bool>,
) {
    match pattern {
        crate::expr::Pattern::Wildcard
        | crate::expr::Pattern::Bind { .. }
        | crate::expr::Pattern::Lit { .. } => {}
        crate::expr::Pattern::Array { elems, .. } => {
            for e in elems {
                visit_pattern_literals(e, app, has_escaping, frozen_cache);
            }
        }
        crate::expr::Pattern::Record { fields, .. } => {
            for (_, p) in fields {
                visit_pattern_literals(p, app, has_escaping, frozen_cache);
            }
        }
        crate::expr::Pattern::Expr { expr } => {
            visit_view_literals(expr, app, false, has_escaping, frozen_cache);
        }
    }
}

/// Walk a view expression tree in a single pass:
/// - Proven-safe `Literal::Str` nodes (`safe_context`, synthetic spans, or
///   Ruby sources with a real `# frozen_string_literal: true` magic comment)
///   are wrapped in `.freeze` so the fallback non-pragma file still gets
///   zero-allocation `opt_str_freeze`.
/// - Any non-frozen `Literal::Str` outside a proven-safe position sets
///   `*has_escaping = true` and is left untouched.
fn visit_view_literals(
    expr: &mut Expr,
    app: &App,
    safe_context: bool,
    has_escaping: &mut bool,
    frozen_cache: &mut crate::det::HashMap<crate::span::FileId, bool>,
) {
    if matches!(&*expr.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } }) {
        if expr.decisions & crate::expr::SOURCE_FILE_PATH != 0 {
            return;
        }
        if expr.hint() == &Some(crate::expr::IrHint::MutableStringLiteral) {
            return;
        }
        if safe_context
            || expr.span.is_synthetic()
            || source_freezes_literals(app, expr.span.file, frozen_cache)
        {
            wrap_literal_freeze(expr);
        } else {
            *has_escaping = true;
        }
        return;
    }

    if expr.hint() == &Some(crate::expr::IrHint::StringBuilderAppend)
        && let ExprNode::Send { recv, args, block, .. } = &mut *expr.node
    {
        if let Some(r) = recv {
            visit_view_literals(r, app, false, has_escaping, frozen_cache);
        }
        for arg in args {
            visit_view_literals(arg, app, true, has_escaping, frozen_cache);
        }
        if let Some(b) = block {
            visit_view_literals(b, app, false, has_escaping, frozen_cache);
        }
        return;
    }

    match &mut *expr.node {
        ExprNode::Defined { .. } => {}
        ExprNode::Hash { entries, .. } => {
            for (k, v) in entries {
                // Ruby freezes bare String hash keys even without `frozen_string_literal: true`.
                if !matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } }) {
                    visit_view_literals(k, app, false, has_escaping, frozen_cache);
                }
                visit_view_literals(v, app, false, has_escaping, frozen_cache);
            }
        }
        ExprNode::StringInterp { parts } => {
            for part in parts {
                if let crate::expr::InterpPart::Expr { expr: inner } = part
                    && !matches!(&*inner.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } })
                {
                    visit_view_literals(inner, app, false, has_escaping, frozen_cache);
                }
            }
        }
        ExprNode::Seq { exprs } => {
            let last = exprs.len().saturating_sub(1);
            for (i, stmt) in exprs.iter_mut().enumerate() {
                if i == last {
                    visit_view_literals(stmt, app, safe_context, has_escaping, frozen_cache);
                } else if !matches!(&*stmt.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } }) {
                    visit_view_literals(stmt, app, false, has_escaping, frozen_cache);
                }
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            visit_view_literals(cond, app, false, has_escaping, frozen_cache);
            visit_view_literals(then_branch, app, safe_context, has_escaping, frozen_cache);
            visit_view_literals(else_branch, app, safe_context, has_escaping, frozen_cache);
        }
        ExprNode::BoolOp { left, right, .. } => {
            visit_view_literals(left, app, safe_context, has_escaping, frozen_cache);
            visit_view_literals(right, app, safe_context, has_escaping, frozen_cache);
        }
        ExprNode::Case { scrutinee, arms } => {
            visit_view_literals(scrutinee, app, false, has_escaping, frozen_cache);
            for arm in arms {
                visit_pattern_literals(&mut arm.pattern, app, has_escaping, frozen_cache);
                if let Some(g) = arm.guard.as_mut() {
                    visit_view_literals(g, app, false, has_escaping, frozen_cache);
                }
                visit_view_literals(&mut arm.body, app, safe_context, has_escaping, frozen_cache);
            }
        }
        ExprNode::Send { recv, method, args, block, .. } => {
            let m = method.as_str();
            let is_view_helper = safe_context
                && recv_const_path_is(recv, &["ActionView", "ViewHelpers"])
                && is_safe_view_helper_method(m);
            let is_inflector = safe_context
                && recv_const_path_is(recv, &["Inflector"])
                && matches!(m, "pluralize" | "pluralize_formatted" | "singularize");
            let is_file_path = recv_const_path_is(recv, &["File"])
                && matches!(m, "basename" | "extname" | "dirname" | "join");
            let is_instrumentation = recv_const_path_is(recv, &["ActiveSupport", "Notifications"])
                && m == "render_finish";
            // Not an app's `direct` helper: its block is app code, which may mutate the string it is handed.
            let is_direct = app.routes.direct_helpers.iter().any(|h| {
                m.strip_suffix("_path").or_else(|| m.strip_suffix("_url")) == Some(h.name.as_str())
            });
            let is_route_or_json = (recv_const_path_is(recv, &["RouteHelpers"]) && !is_direct)
                || recv_const_path_is(recv, &["JsonBuilder"]);

            if is_view_helper || is_inflector || is_file_path || is_instrumentation || is_route_or_json {
                let allow_opts = recv_const_path_is(recv, &["RouteHelpers"])
                    || (is_view_helper && is_options_hash_view_helper(m));
                for arg in args {
                    visit_safe_helper_arg(arg, app, allow_opts, has_escaping, frozen_cache);
                }
                if let Some(b) = block {
                    visit_view_literals(b, app, false, has_escaping, frozen_cache);
                }
                return;
            }

            if let Some(r) = recv {
                visit_view_literals(r, app, false, has_escaping, frozen_cache);
            }
            for arg in args {
                visit_view_literals(arg, app, false, has_escaping, frozen_cache);
            }
            if let Some(b) = block {
                visit_view_literals(b, app, false, has_escaping, frozen_cache);
            }
        }
        _ => {
            expr.node
                .for_each_child_mut(&mut |c| visit_view_literals(c, app, false, has_escaping, frozen_cache));
        }
    }
}

/// The html view classes `emit_lowered_views` writes, paired with their
/// views, before rendering. Shared with `emit::futamura::routes`.
pub(crate) fn lowered_view_lcs(app: &App) -> (Vec<&crate::dialect::View>, Vec<LibraryClass>) {
    let (html_views, mut lcs) = lowered_view_lcs_pre_helper(app, app.native_object_extend);
    library::apply_helper_lowering(&mut lcs, app);
    finish_lowered_view_lcs(&mut lcs, app);
    (html_views, lcs)
}

/// The html-view half of `lowered_view_lcs`, up to (not including)
/// `apply_helper_lowering`. Split out so `emit_lowered_views_and_jbuilder`
/// can run that one pass ONCE over the html AND jbuilder `LibraryClass`es
/// together (see its doc comment) while every other pass — before and
/// after — stays exactly where it was, per format.
fn lowered_view_lcs_pre_helper(app: &App, cruby: bool) -> (Vec<&crate::dialect::View>, Vec<LibraryClass>) {
    // Lower every view through ONE per-app context, then run the
    // Ruby-family passes over the whole group at once — per-view pass
    // application rebuilt the scope/assoc/helper registries for every
    // template, which is quadratic in app size (the mastodon playground
    // transpile blew its budget on it).
    let vctx = crate::lower::ViewLowerCtx::new(app)
        .observe_form_with_entry()
        .ground_blank_calls()
        .collapse_render_options()
        .with_dynamic_form_fields(cruby || app.native_object_extend);
    let html_views: Vec<&crate::dialect::View> = app
        .views
        .iter()
        .filter(|v| crate::lower::view::lowers_through_view_path(v))
        .collect();
    let mut lcs: Vec<LibraryClass> = html_views.iter().map(|v| vctx.lower(v)).collect();
    // Normalize scope chains opened in the template itself — lobsters'
    // _listdetail runs `story.merged_stories.not_deleted.includes(...)`
    // — then resolve bare app-helper calls (`avatar_img(...)` →
    // `ApplicationHelper.avatar_img(...)`). Scope lowering is a strict
    // no-op for scope-free apps (the blog), and a view LC is never a
    // model, so only the call-site rewrite arm runs.
    library::apply_scope_lowering(&mut lcs, app);
    (html_views, lcs)
}

/// The html-view half of `lowered_view_lcs` AFTER `apply_helper_lowering`.
fn finish_lowered_view_lcs(lcs: &mut Vec<LibraryClass>, app: &App) {
    // Whatever `apply_helper_lowering` did not claim as an app helper
    // and the route table DOES answer is a route helper called outside
    // URL position — `rails_blob_path` in a `data:` hash. It gets the
    // same `RouteHelpers.` receiver `link_to`'s URL argument gets.
    crate::lower::route_helper_receiver::qualify_lcs(lcs, app);
    // A record handed to a path helper becomes its slug here, not
    // inside the helper (no-op unless a model overrides `to_param`).
    library::apply_route_param_lowering(lcs, app);
    // A helper handed `raw(x)` retargets to a `_raw` clone in which
    // that argument's escaping comes off (no-op without such a site).
    library::apply_raw_helper_monomorphization(lcs, app);
    library::apply_time_current_lowering(lcs, app);
    library::apply_duration_lowering(lcs, app);
    library::apply_time_format_lowering(lcs, app);
    library::apply_dynamic_render_options_lowering(lcs);
    // A view whose own namespace shadows a top-level app class
    // (`Views::Stats` over `Stats`) must reference it absolutely, or
    // Ruby resolves the inner module first. No-op unless a view
    // directory shares a name with a class.
    library::apply_constant_rooting(lcs, app, library::RootingScope::AppAndRuntime);
    // Give each view a `<name>_into(io, …)` variant and point
    // view-to-view appends at it, so a nested fragment is written into
    // the caller's buffer instead of being materialised as a string
    // that the caller then appends. Ruby-family only: the construct
    // needs a mutable buffer a callee can write through.
    crate::lower::view_buffer_passing::apply(lcs);
    // And the same for a block-taking tag helper: `io << Helper.tag(a)
    // do … end` becomes `Helper.tag_into(io, a) do … end`, the block
    // appending into the view's own buffer. The variants are added on
    // the helper side (`emit_library_class_decls`) from the same table.
    crate::lower::tag_block_passing::apply_views(lcs, &crate::lower::tag_block_passing::variants(app));
}

/// Lower each json-format `app.views` entry through `jbuilder_to_library`
/// and emit the resulting `LibraryClass` as a Ruby source file under
/// `app/views/<dir>/<base>_json.rb`. Method body uses the same
/// io-accumulator shape as html views; values flow through
/// `JsonBuilder.encode_value`.
pub fn emit_lowered_jbuilder_views(app: &App) -> Vec<EmittedFile> {
    let (jbuilder_views, mut lcs) = jbuilder_view_lcs_pre_helper(app);
    library::apply_helper_lowering(&mut lcs, app);
    // Nested in `Views::…` like an ERB view, so rooted like one (#2494).
    library::apply_constant_rooting(&mut lcs, app, library::RootingScope::AppAndRuntime);
    emit_jbuilder_view_files(&jbuilder_views, &lcs, app)
}

/// The jbuilder half of `emit_lowered_jbuilder_views`, up to (not
/// including) `apply_helper_lowering`. Split out, like
/// `lowered_view_lcs_pre_helper`, so `emit_lowered_views_and_jbuilder`
/// can run that one pass once over BOTH formats' `LibraryClass`es.
fn jbuilder_view_lcs_pre_helper(app: &App) -> (Vec<&crate::dialect::View>, Vec<LibraryClass>) {
    let jbuilder_views: Vec<&crate::dialect::View> = app.views.iter().filter(|v| v.jbuilder).collect();
    // A jbuilder view is a module function exactly like an ERB one
    // (`Views::<X>.<template>_json`, no controller instance), but
    // unlike ERB views this tree never ran `apply_helper_lowering` on
    // it — `emit_library_class_decls` (the ERB/model/controller path)
    // is the only caller. A bare `helper_method`-marked call (Devise's
    // `current_user`, an app's own `helper_method :platform`) stayed
    // unrewritten and raised `NameError`/`NoMethodError` at the first
    // render that reached it. Invisible for most jbuilder views because
    // nothing in them typically calls one, and invisible inside
    // `json.cache! key do … end` before roundhouse 981ce8e30
    // specifically because the pre-981ce8e3 transparent `cache!`
    // handling dropped the key expression on the floor rather than
    // lowering it — so a key like `[current_user, @widgets]` was never
    // even reached. 981ce8e30's whole-template `cache!`
    // (`walk_cached_template`) lowers the key for real, which is what
    // exposed the gap.
    let lcs: Vec<LibraryClass> = jbuilder_views
        .iter()
        .map(|v| {
            let mut lc = crate::lower::lower_jbuilder_to_library_class(v, app);
            library::apply_zoned_json_time_lowering(std::slice::from_mut(&mut lc), app);
            lc
        })
        .collect();
    (jbuilder_views, lcs)
}

fn emit_jbuilder_view_files(
    jbuilder_views: &[&crate::dialect::View],
    lcs: &[LibraryClass],
    app: &App,
) -> Vec<EmittedFile> {
    jbuilder_views
        .iter()
        .zip(lcs.iter())
        .flat_map(|(v, lc)| {
            let out_path = jbuilder_view_output_path(v.name.as_str());
            emit_view_pair(lc, app, out_path)
        })
        .collect()
}

/// `emit_lowered_views` and `emit_lowered_jbuilder_views` combined, for
/// the real per-app pipeline (`emit_spinel_with_param_binds`), sharing
/// ONE `apply_helper_lowering` call over BOTH formats' `LibraryClass`es
/// instead of each format running it separately over its own slice.
///
/// Why this has to be one call (roundhouse #1034, CodeRabbit): an html
/// view and a jbuilder view can reopen the SAME `Views::<Plural>`
/// module (`app/views/widgets/index.html.erb` and
/// `app/views/widgets/show.json.jbuilder` both land in `Views::Widgets`)
/// and each call the same hoistable helper (`image_tag("boost.svg",
/// alt: "…")`) with the same first string literal but a different
/// `alt:`. `apply_helper_lowering`'s tail, `hoist_pure_helper_constants`,
/// dedupes a hoisted constant's name against a `used` set built fresh
/// FOR THE SLICE IT IS GIVEN (already fixed within a single format by
/// `jbuilder_helper_hoist_cross_view.rs`'s regression, which gave every
/// jbuilder view one shared call) — but `emit_lowered_views` and
/// `emit_lowered_jbuilder_views` each build their OWN slice and call it
/// separately, so the two formats never learned about each other's
/// allocation: both mint the identical `HOISTED_IMAGE_TAG_BOOST_SVG`
/// constant into the same Ruby module, and at load time the second
/// file's top-level assignment silently overwrites the first's.
///
/// Combining the slices for this one pass (then splitting them back
/// apart for each format's own remaining passes) gives the dedupe the
/// cross-format visibility it needs, exactly as combining jbuilder's
/// own per-view slices did for the jbuilder-jbuilder case.
pub(crate) fn emit_lowered_views_and_jbuilder(app: &App, cruby: bool) -> Vec<EmittedFile> {
    emit_lowered_views_and_jbuilder_with_lcs(app, cruby).0
}

fn emit_lowered_views_and_jbuilder_with_lcs(
    app: &App,
    cruby: bool,
) -> (Vec<EmittedFile>, Vec<LibraryClass>) {
    let (html_views, mut html_lcs) = lowered_view_lcs_pre_helper(app, cruby);
    // Not in `lowered_view_lcs_pre_helper`: the views-only entry points serve harnesses that load the views without ActiveSupport::Notifications, which only a whole tree ships.
    crate::lower::view_instrumentation::apply(&html_views, &mut html_lcs, app);
    let (jbuilder_views, jbuilder_lcs) = jbuilder_view_lcs_pre_helper(app);
    let html_len = html_lcs.len();
    let mut combined = html_lcs;
    combined.extend(jbuilder_lcs);
    library::apply_helper_lowering(&mut combined, app);
    let jbuilder_lcs = combined.split_off(html_len);
    route_args::note_classes(&jbuilder_lcs);
    let mut html_lcs = combined;
    finish_lowered_view_lcs(&mut html_lcs, app);
    // Constant rooting over BOTH formats (#2494). A jbuilder view nests
    // in `Views::…` exactly as an ERB one does, so its template constants
    // need the same rooting, and each format's directories open
    // namespaces that shadow the other's references: a jbuilder-only
    // `app/views/api/v1/audit/` makes the `Views::Api::V1::Audit` that
    // captures a sibling's `Audit::Score`. The html slice was rooted
    // above against its own names; the pass is idempotent (a rooted
    // head is skipped), so this second run only adds what the combined
    // view of the namespaces reveals.
    let html_len = html_lcs.len();
    html_lcs.extend(jbuilder_lcs);
    library::apply_constant_rooting(&mut html_lcs, app, library::RootingScope::AppAndRuntime);
    let jbuilder_lcs = html_lcs.split_off(html_len);

    let mut files: Vec<EmittedFile> = html_views
        .iter()
        .zip(html_lcs.iter())
        .flat_map(|(v, lc)| {
            let out_path = view_output_path(&crate::lower::view::view_output_stem(v));
            emit_view_pair(lc, app, out_path)
        })
        .collect();
    files.extend(emit_jbuilder_view_files(&jbuilder_views, &jbuilder_lcs, app));
    html_lcs.extend(jbuilder_lcs);
    (files, html_lcs)
}

/// Map a view name (`articles/index`, `articles/_article`,
/// `layouts/application`) to the output path under `app/views/`.
/// Partials retain their leading underscore in the basename so the
/// require-relative graph keeps working without a separate alias step.
fn view_output_path(view_name: &str) -> PathBuf {
    PathBuf::from(format!("app/views/{view_name}.rb"))
}

/// Jbuilder counterpart of `view_output_path`. The `_json` suffix
/// matches the lowered method name and prevents path collision with
/// the html sibling: `articles/_article.json.jbuilder` →
/// `app/views/articles/_article_json.rb`.
fn jbuilder_view_output_path(view_name: &str) -> PathBuf {
    PathBuf::from(format!("app/views/{view_name}_json.rb"))
}

/// Spinel-shape emit: lowered IR rendered as runnable Ruby. Composes
/// the five `emit_lowered_*` functions into a single project — schema,
/// routes, models, controllers, views — laid out under the spinel
/// target's directory shape (app/, config/, test/). The natural
/// validation target of the lowering pipeline: CRuby executes the
/// output until spinel grows its own test runner.
///
/// Every emitted test file ends with an explicit per-test driver
/// shim (`render_autorun_shim`). Mirrors the role Crystal's
/// `macro inherited` plays at Crystal compile time and TS's
/// `discover_tests(klass)` plays at JS load time. The shim works
/// under both CRuby and spinel-AOT — same file, same mechanism, no
/// reliance on Minitest's at_exit autorun (which spinel can't see and
/// which would have CRuby double-run every test if combined with the
/// shim).
pub fn emit_spinel(app: &App) -> Vec<EmittedFile> {
    emit_spinel_with_param_binds(
        app,
        crate::build_target::BuildTarget::Spinel.param_binds_enabled(None),
        false,
    )
}

/// Ruby-family emit with the build target's resolved bind policy.
///
/// `cruby` says the tree runs on a real Ruby VM (the ruby and jruby
/// trees) rather than being compiled by spinel AOT. It reaches the
/// per-test driver's `FAIL` report (`render_autorun_shim`) and gates
/// Spinel-only lowering such as `OpenSSL::PKey::RSA.new` PEM rewriting.
pub(crate) fn emit_spinel_with_param_binds(app: &App, param_binds: bool, cruby: bool) -> Vec<EmittedFile> {
    crate::lower::model_to_library::schema::decimal_reads(|| emit_spinel_in_scope(app, param_binds, cruby))
}

fn emit_spinel_in_scope(app: &App, param_binds: bool, cruby: bool) -> Vec<EmittedFile> {
    expr::with_spinel_app_emit(!cruby && !expr::carries_body_statements(), || {
        emit_spinel_with_param_binds_inner(app, param_binds, cruby)
    })
}

fn emit_spinel_with_param_binds_inner(app: &App, param_binds: bool, cruby: bool) -> Vec<EmittedFile> {
    let _indexes = library::install_lookup_indexes(app);
    let _tracking = library::UserInputTrackingGuard::install(app);
    let mut files = Vec::new();
    files.extend(emit_lowered_schema_pair(app));
    files.extend(emit_lowered_migrations_pair(app));
    // routes.rb gets a require-relative header prepended (see
    // emit_lowered_routes); emit the .rb via that path, then derive
    // the .rbs sidecar from the same funcs without the header.
    let route_funcs = crate::lower::routes_to_library::lower_routes_to_guarded_dispatch_functions_for(app, cruby);
    files.push(emit_lowered_routes_for(app, cruby));
    files.extend(rbs_only_from_funcs(
        &route_funcs,
        PathBuf::from("config/routes.rb"),
    ));
    let importmap_funcs = crate::lower::lower_importmap_to_library_functions(app);
    if !importmap_funcs.is_empty() {
        files.extend(library::emit_module_file_pair(
            &importmap_funcs,
            app,
            PathBuf::from("config/importmap.rb"),
        ));
    } else {
        // The scaffold main.rb `require_relative`s this file
        // unconditionally — spinel's static require graph has no
        // begin/rescue escape hatch (the CRuby overlay's conditional
        // require is exactly that hatch). A source app without an
        // importmap still needs the file to exist; a bare reopen keeps
        // the `runtime/importmap.rb` fallback's pins/entry standing.
        files.push(EmittedFile {
            path: PathBuf::from("config/importmap.rb"),
            content: "# No importmap in the source app; the runtime/importmap\n\
                      # fallback's empty pins stand. This file exists because the\n\
                      # scaffold main.rb requires it unconditionally (spinel AOT\n\
                      # resolves the whole require graph statically).\n\
                      module Importmap\n\
                      end\n"
                .to_string(),
        });
    }

    // Per-app Rails::Application reopen (config/application.rb) — the
    // app's real config methods (`read_only?`, `name`, `domain`) so
    // `Rails.application.<m>` dispatches to them instead of the empty
    // runtime shim. Same unconditional-require contract as importmap:
    // apps without one get a bare reopen stub.
    match emit_rails_application(app) {
        Some(f) => files.push(f),
        None => files.push(EmittedFile {
            path: PathBuf::from("config/application.rb"),
            content: "# No config/application.rb methods in the source app; the\n\
                      # runtime's empty Rails::Application shim stands. This file\n\
                      # exists because the scaffold main.rb requires it\n\
                      # unconditionally (spinel AOT resolves the whole require\n\
                      # graph statically).\n\
                      module Rails\n\
                      \x20\x20class Application\n\
                      \x20\x20end\n\
                      end\n"
                .to_string(),
        }),
    }
    let (model_files, model_lcs) = emit_lowered_models_with_param_binds_and_lcs(app, param_binds, cruby);
    files.extend(model_files);
    if let Some(f) = library::emit_relation_scope_delegates(app, cruby) {
        files.push(f);
    }
    let (controller_files, controller_lcs) =
        emit_lowered_controllers_with_param_binds_and_lcs(app, param_binds, cruby);
    files.extend(controller_files);
    // One combined call, not `emit_lowered_views` then
    // `emit_lowered_jbuilder_views` separately (roundhouse #1034,
    // CodeRabbit): see `emit_lowered_views_and_jbuilder`'s doc comment
    // for why the two formats' hoisted helper constants must share one
    // `apply_helper_lowering` pass when they land in the same app.
    let (view_files, view_lcs) = crate::lower::view_to_library::with_lazy_layout_body(cruby, || {
        emit_lowered_views_and_jbuilder_with_lcs(app, cruby)
    });
    files.extend(view_files);
    if cruby {
        files.push(type_hints::emit_type_hints(app, &model_lcs, &controller_lcs, &view_lcs));
    }

    // RouteHelpers — `app/route_helpers.rb` with `def self.<x>_path(args)`
    // per named route. Generated from `app.routes`; supersedes the
    // hand-written `runtime/ruby/action_view/route_helpers.rb` (which
    // is being kept for backward compat until callers migrate).
    let mut route_helper_funcs = if cruby {
        crate::lower::lower_cruby_route_helpers(app)
    } else {
        crate::lower::lower_ruby_family_route_helpers(app)
    };
    crate::lower::routes_to_library::guard_required_segments(&mut route_helper_funcs, app, cruby);
    route_args::note_helpers(&route_helper_funcs);
    // The segment interpolations stay bare. `to_param` used to be
    // applied here, to every segment of every helper — which reads as
    // Rails-faithful but isn't, because our segments are declared
    // `String` and Rails' are untyped: under AOT the record was already
    // coerced away by the time the body ran. It now happens at the call
    // site, where the record still is one
    // (`library::apply_route_param_lowering`).
    if !route_helper_funcs.is_empty() {
        let mut pair = library::emit_module_file_pair(
            &route_helper_funcs,
            app,
            PathBuf::from("app/route_helpers.rb"),
        );
        if cruby {
            if let Some(rb) = pair.iter_mut().find(|f| f.path == PathBuf::from("app/route_helpers.rb")) {
                rb.content.push_str(
                    "\nmodule RouteHelpers\n\
                     \x20\x20def self._apply_script_name(path, explicit = :__rh_unset)\n\
                     \x20\x20\x20\x20sn = if explicit == :__rh_unset\n\
                     \x20\x20\x20\x20\x20\x20thr_sn = Thread.current[:__rh_explicit_script_name]\n\
                     \x20\x20\x20\x20\x20\x20if !thr_sn.nil?\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20thr_sn.to_s\n\
                     \x20\x20\x20\x20\x20\x20else\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20req = defined?(ActionController::Current) ? ActionController::Current.request : nil\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20req ? req.script_name.to_s : \"\"\n\
                     \x20\x20\x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20else\n\
                     \x20\x20\x20\x20\x20\x20explicit.to_s\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20sn = sn.chomp(\"/\")\n\
                     \x20\x20\x20\x20return path if sn.empty?\n\
                     \x20\x20\x20\x20return sn if path == \"/\"\n\
                     \x20\x20\x20\x20return \"#{sn}#{path}\" if path.start_with?(\"/\")\n\
                     \x20\x20\x20\x20path\n\
                     \x20\x20end\n\n\
                     \x20\x20def self._capture_opts(params = {})\n\
                     \x20\x20\x20\x20params\n\
                     \x20\x20end\n\n\
                     \x20\x20def self._with_query_suffix(opts)\n\
                     \x20\x20\x20\x20opts_h = opts.is_a?(Hash) ? opts : {}\n\
                     \x20\x20\x20\x20has_sn = opts_h.key?(:script_name) || opts_h.key?(\"script_name\")\n\
                     \x20\x20\x20\x20if has_sn\n\
                     \x20\x20\x20\x20\x20\x20prev = Thread.current[:__rh_explicit_script_name]\n\
                     \x20\x20\x20\x20\x20\x20raw_sn = opts_h.key?(:script_name) ? opts_h[:script_name] : opts_h[\"script_name\"]\n\
                     \x20\x20\x20\x20\x20\x20Thread.current[:__rh_explicit_script_name] = raw_sn.nil? ? \"\" : raw_sn.to_s\n\
                     \x20\x20\x20\x20\x20\x20begin\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20path = yield\n\
                     \x20\x20\x20\x20\x20\x20ensure\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20Thread.current[:__rh_explicit_script_name] = prev\n\
                     \x20\x20\x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20else\n\
                     \x20\x20\x20\x20\x20\x20path = yield\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20suffix = RouteHelpers.query_suffix(opts_h)\n\
                     \x20\x20\x20\x20# Not a second slash: the root path ends in the one `trailing_slash:` asks for.\n\
                     \x20\x20\x20\x20path + (path.end_with?(\"/\") ? suffix.delete_prefix(\"/\") : suffix)\n\
                     \x20\x20end\n\n\
                     \x20\x20def self._append_extra_query(path, extra, handle_anchor)\n\
                     \x20\x20\x20\x20return _apply_script_name(path) if extra.nil?\n\
                     \x20\x20\x20\x20raise ArgumentError, \"wrong number of arguments\" unless extra.is_a?(Hash)\n\
                     \x20\x20\x20\x20return _apply_script_name(path) if extra.empty?\n\
                     \x20\x20\x20\x20anchor_val = nil\n\
                     \x20\x20\x20\x20explicit_script_name = :__rh_unset\n\
                     \x20\x20\x20\x20filtered = {}\n\
                     \x20\x20\x20\x20extra.each do |k, v|\n\
                     \x20\x20\x20\x20\x20\x20ks = k.to_s\n\
                     \x20\x20\x20\x20\x20\x20if ks == \"script_name\"\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20explicit_script_name = v.nil? ? \"\" : v.to_s\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20next\n\
                     \x20\x20\x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20\x20\x20next if ks == \"original_script_name\"\n\
                     \x20\x20\x20\x20\x20\x20next if v.nil?\n\
                     \x20\x20\x20\x20\x20\x20if handle_anchor && ks == \"anchor\"\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20anchor_val = v\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20next\n\
                     \x20\x20\x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20\x20\x20next if ks == \"only_path\" || ks == \"host\" || ks == \"protocol\" || ks == \"port\" || ks == \"subdomain\" || ks == \"domain\" || ks == \"trailing_slash\"\n\
                     \x20\x20\x20\x20\x20\x20next if (v.is_a?(Array) || v.is_a?(Hash)) && v.empty?\n\
                     \x20\x20\x20\x20\x20\x20filtered[k] = v\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20base, existing_fragment = path.split(\"#\", 2)\n\
                     \x20\x20\x20\x20out = _apply_script_name(base, explicit_script_name)\n\
                     \x20\x20\x20\x20unless filtered.empty?\n\
                     \x20\x20\x20\x20\x20\x20q = ActionView::ViewHelpers.to_query(filtered)\n\
                     \x20\x20\x20\x20\x20\x20out = out + (out.include?(\"?\") ? \"&\" : \"?\") + q unless q.empty?\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20if !anchor_val.nil?\n\
                     \x20\x20\x20\x20\x20\x20out = \"#{out}##{ActionView::ViewHelpers.url_encode(anchor_val.to_s)}\"\n\
                     \x20\x20\x20\x20elsif !existing_fragment.nil?\n\
                     \x20\x20\x20\x20\x20\x20out = \"#{out}##{existing_fragment}\"\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20\x20\x20out\n\
                     \x20\x20end\n\n\
                     \x20\x20singleton_methods(false).each do |name|\n\
                     \x20\x20\x20\x20text = name.to_s\n\
                     \x20\x20\x20\x20next unless text.end_with?(\"_path\")\n\
                     \x20\x20\x20\x20url_name = :\"#{text.delete_suffix(\"_path\")}_url\"\n\
                     \x20\x20\x20\x20next if respond_to?(url_name)\n\
                     \x20\x20\x20\x20define_singleton_method(url_name) do |*args, **kwargs|\n\
                     \x20\x20\x20\x20\x20\x20defaults = (defined?(::Rails) && ::Rails.respond_to?(:application) && ::Rails.application.respond_to?(:default_url_options) ? ::Rails.application.default_url_options : nil) || {}\n\
                     \x20\x20\x20\x20\x20\x20merged = defaults.empty? ? kwargs : defaults.merge(kwargs)\n\
                     \x20\x20\x20\x20\x20\x20path_kwargs = merged.reject { |k, _| %i[host protocol port only_path subdomain domain trailing_slash].include?(k) }\n\
                     \x20\x20\x20\x20\x20\x20path = public_send(name, *args, **path_kwargs)\n\
                     \x20\x20\x20\x20\x20\x20return path if merged[:only_path]\n\
                     \x20\x20\x20\x20\x20\x20url_opts = merged.select { |k, _| %i[host protocol port].include?(k) }\n\
                     \x20\x20\x20\x20\x20\x20ActionView::ViewHelpers.url_for_options(path, url_opts)\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20end\n\n\
                     \x20\x20def self.included(base)\n\
                     \x20\x20\x20\x20singleton_methods(false).each do |name|\n\
                     \x20\x20\x20\x20\x20\x20next if name == :included || name == :extended || name == :routes || name == :_append_extra_query || name == :_apply_script_name || name == :_capture_opts || name == :_with_query_suffix || base.method_defined?(name)\n\
                     \x20\x20\x20\x20\x20\x20base.define_method(name) { |*args, **kwargs, &block| RouteHelpers.public_send(name, *args, **kwargs, &block) }\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20end\n\n\
                     \x20\x20def self.extended(base)\n\
                     \x20\x20\x20\x20singleton_methods(false).each do |name|\n\
                     \x20\x20\x20\x20\x20\x20next if name == :included || name == :extended || name == :routes || name == :_append_extra_query || name == :_apply_script_name || name == :_capture_opts || name == :_with_query_suffix || base.respond_to?(name)\n\
                     \x20\x20\x20\x20\x20\x20base.define_singleton_method(name) { |*args, **kwargs, &block| RouteHelpers.public_send(name, *args, **kwargs, &block) }\n\
                     \x20\x20\x20\x20end\n\
                     \x20\x20end\n\
                     end\n"
                );
            }
        }
        files.extend(pair);
    }

    // Seeds — `db/seeds.rb` as a `Seeds.run` module method. Mirrors
    // the TS pipeline; was previously missing from spinel emit.
    let seeds_funcs = crate::lower::lower_seeds_to_library_functions(app);
    if !seeds_funcs.is_empty() {
        let mut pair = library::emit_module_file_pair(
            &seeds_funcs,
            app,
            PathBuf::from("db/seeds.rb"),
        );
        if let Some(seeds_rb) = pair.iter_mut().find(|f| f.path == PathBuf::from("db/seeds.rb")) {
            seeds_rb.content.push_str(
                "\nmodule Rails\n  class Application\n    def load_seed\n      Seeds.run\n      nil\n    end\n  end\nend\n",
            );
        }
        files.extend(pair);
    }

    // Lower fixtures up-front so the test_helper renderer can list them
    // explicitly (replacing the source-side `Object.constants.sort.each`
    // + `Object.const_get` scan, which violates the spinel subset).
    // Same `fixture_lcs` is reused below for the per-fixture file emit
    // and for `fixture_extras` synthesized siblings.
    let mut fixture_lcs = if cruby {
        crate::lower::lower_fixtures_to_library_classes_identified(app)
    } else {
        crate::lower::lower_fixtures_to_library_classes_keeping_keys(app)
    };
    // Same vestige as the view pipeline above, for the same reason:
    // fixture classes are synthesized here, after the shared post-
    // analyze hooks have already run over the App, so an ERB tag's
    // `<%= 1.hour.ago %>` reaches emit ungrounded unless it takes the
    // rewrite on the way out. No-op for fixtures without ERB.
    library::apply_duration_lowering(&mut fixture_lcs, app);
    // Rails' fixture accessor is MEMOIZED per test; ours was a fresh
    // `find` per call, so a mutation and a save through two calls
    // touched two different objects. Ruby-family only — the cache is
    // class state on a module, which the strict targets' fixture
    // modules have no home for. See `apply_fixture_memoization`.
    library::apply_fixture_memoization(&mut fixture_lcs);

    // Per-test truncation, shared by `SchemaSetup.reset!` in the test
    // helper and by each test file's autorun shim below. ONE list: the
    // two disagreeing was the bug — the shim truncated correctly while
    // the helper's stale `Article`/`Comment` pair no-opped, so
    // `reset!` re-loaded every fixture onto rows it had not removed
    // (campfire: `UNIQUE constraint failed: accounts.singleton_guard`).
    //
    // Only models with a backing schema table get an
    // `_adapter_truncate` (synthesized by push_adapter_methods under
    // the same gate). Abstract parents like ApplicationRecord have no
    // table → no truncate method → calling it falls through to
    // ActiveRecord::Base and raises NotImplementedError. Skip them.
    let is_pg_test = crate::emit::shared::schema_sql::Dialect::for_app(app)
        == crate::emit::shared::schema_sql::Dialect::Postgres;
    let mut truncate_lines: Vec<String> = if is_pg_test {
        // PostgreSQL truncates all tables in one round-trip with
        // `RESTART IDENTITY CASCADE`, avoiding N separate `TRUNCATE` round-trips
        // per test case and keeping emitted test shims compact.
        let tables: Vec<String> = app
            .schema
            .tables
            .iter()
            .filter(|(_, t)| t.view.is_none() && t.virtual_module.is_none())
            .map(|(name, _)| format!("\"{}\"", name.as_str().replace('"', "\"\"")))
            .collect();
        if tables.is_empty() {
            Vec::new()
        } else {
            let sql = format!("TRUNCATE TABLE {} RESTART IDENTITY CASCADE", tables.join(", "));
            vec![format!("Db.exec({})", expr::ruby_str_literal(&sql))]
        }
    } else {
        let mut lines: Vec<String> = app
            .models
            .iter()
            .filter(|m| app.schema.tables.contains_key(&m.table.0))
            .map(|m| format!("{}._adapter_truncate", m.name.0.as_str()))
            .collect();
        // A table with NO model still holds rows a test wrote, and
        // reloading fixtures on top of them is the same bug the shared list
        // above exists to prevent. campfire's `message_search_index` is the
        // case: an fts5 virtual table the app keeps in step by hand
        // (`Message::Searchable`), so every message insert added a row that
        // nothing cleared, and the second fixture load hit `constraint
        // failed` on a rowid it had already used.
        //
        // `DELETE FROM` rather than a synthesized `_adapter_truncate`:
        // there is no model to synthesize it onto, and a virtual table has
        // no AUTOINCREMENT sequence to reset.
        let modelled: crate::det::HashSet<&str> =
            app.models.iter().map(|m| m.table.0.as_str()).collect();
        for (name, _table) in &app.schema.tables {
            if !modelled.contains(name.as_str()) {
                lines.push(format!("Db.exec(\"DELETE FROM {}\")", name.as_str()));
            }
        }
        lines
    };

    // Test bootstrap. The canonical content (LOAD_PATH wiring,
    // SqliteAdapter setup, RequestDispatch + ActionResponse +
    // SchemaSetup modules) lives at `runtime/spinel/test/test_helper.rb`
    // so the standalone fixture and overlay flows share one source.
    // The renderer substitutes the three per-app pieces the source
    // carries blog-shaped stand-ins for — see `render_test_helper`.
    // Emitted unconditionally — every spinel project carries the helper
    // even when no test files are produced yet.
    let helper_ivars = if cruby {
        library::helper_and_view_ivars(app)
    } else {
        Vec::new()
    };
    files.push(EmittedFile {
        path: PathBuf::from("test/test_helper.rb"),
        content: render_test_helper(&fixture_lcs, &truncate_lines, &helper_ivars, cruby),
    });

    // Test fixtures — one `<Plural>Fixtures` LibraryClass per YAML file
    // under `test/fixtures/`, rendered to `test/fixtures/<plural>.rb`.
    // Mirrors the TS pattern at `typescript.rs:302-306`. Available for
    // emitted tests to consume via `ArticlesFixtures.one()` (the call
    // shape `lower_test_modules_to_library_classes` rewrites
    // `articles(:one)` to).
    for lc in &fixture_lcs {
        let stem = fixture_file_stem(lc.name.0.as_str());
        let out_path = PathBuf::from(format!("test/fixtures/{stem}.rb"));
        files.extend(library::emit_library_class_pair(lc, app, out_path));
    }

    // Test modules — lower each `XTest` class into a `LibraryClass`
    // whose methods are `def test_<snake>` blocks (one per `test "..."`
    // macro), then render to `test/models/<stem>_test.rb` or
    // `test/controllers/<stem>_test.rb` depending on the class name
    // suffix. Mirrors `typescript.rs:308-325`. Empty extras for now
    // (the lowerer registers minitest baseline + framework stubs +
    // fixture helpers internally); broader extras assembly can land
    // when a test body needs more than the lowerer's own registry.
    if !app.test_modules.is_empty() {
        // Each `<Plural>Fixtures` LibraryClass surfaces its label
        // methods (typed `() -> Class<Model>`) and `_fixtures_load!`
        // through the registry so test bodies that bind a local from
        // `ArticlesFixtures.one` get the parent's class type — which
        // is what the has-many `.create`/`.build` rewrite consults to
        // de-magic `article.comments.create(...)` into
        // `Comment.create(article_id: article.id, ...)`.
        // App models ride along beside the fixture classes. A test body
        // names them constantly — `users(:david).rooms.last` — and with
        // no entry the has_many reader resolves to nothing, so the
        // record never types and every type-directed rewrite downstream
        // (the route-helper id projection among them) declines.
        //
        // Inside a diagnostic scope, and the collected diagnostics are
        // DROPPED: this is a second call to the model lowerer purely for
        // its registry, and letting it report again duplicated 58
        // `unsupported` entries into campfire's ledger — the same gaps,
        // counted twice, which is worse than not knowing.
        let model_registry = crate::lower::model_to_library::request_finder_registry(&app.models, &app.schema, false);
        let subclasses = crate::lower::test_module_to_library::model_subclasses::model_subclasses(app, &model_registry);
        let mut test_models = std::borrow::Cow::Borrowed(&app.models[..]);
        if !subclasses.is_empty() {
            test_models.to_mut().extend(subclasses.iter().map(|(model, _)| model.clone()));
        }
        let fixture_extras: Vec<(crate::ident::ClassId, crate::analyze::ClassInfo)> = fixture_lcs
            .iter()
            .map(|lc| (lc.name.clone(), crate::lower::class_info_from_library_class(lc)))
            .chain(model_registry.iter().map(|(id, info)| (id.clone(), info.clone())))
            .chain(subclasses.into_iter().map(|(model, info)| (model.name, info)))
            .collect();
        // A test body's `_url` answers absolute, on the session's host,
        // as the Ruby family's jbuilder `_url` does (see the pass).
        let test_modules =
            crate::lower::test_module_to_library::ruby_family_absolute_test_urls(&app.test_modules);
        let mut test_lowered = crate::lower::test_module_to_library::lower_test_modules_with_inner_full(
            &test_modules,
            &app.fixtures,
            &test_models,
            fixture_extras,
            &crate::lower::routes::ruby_family_helper_id_segments(app),
            &crate::lower::routes::direct_helper_names(app),
            true,
            cruby,
            app.native_object_extend,
        );
        // The url-rewritten copy of every test module is lowering input
        // only. It is as large as the lowered classes, so free it before
        // the passes below rather than holding both to the end of emit.
        drop(test_modules);
        // A test body writes the same relation chains an app body does —
        // `@room.messages.ordered`, `user.push_subscriptions.find_by(…)`,
        // `room.memberships.grant_to(users)`. The has_many reader hands
        // back the arel-inlined Array, so every one of those needs the
        // association-seeded Relation that `apply_scope_lowering` builds
        // (`Relation.new(Message).where(room_id: @room.id).ordered`). It
        // runs over models, controllers, helpers and views; the test
        // classes were the one lowered family it never saw, so the exact
        // chain that compiled inside a controller raised NoMethodError
        // one file over.
        //
        // This is the same drift wall 21 found on the REGISTRY side (test
        // bodies typed against a registry with no scopes in it). Same two
        // sides, same fix: one seam, both callers.
        //
        // Inner classes ride along — a `class Validatable` declared in a
        // test body is an ordinary lowered class and may query too. No
        // entry in `app.models` matches a test class, so the model-only
        // half (scope-method synthesis, `push_scope_variants`) is inert
        // here and only the call-site rewrite runs.
        {
            // Moved out, not cloned: a copy of every lowered test class
            // doubled the heap's largest holding for these passes.
            let inner_counts: Vec<usize> = test_lowered.iter().map(|m| m.inner_classes.len()).collect();
            let mut constants = Vec::with_capacity(test_lowered.len());
            let mut test_lcs: Vec<crate::dialect::LibraryClass> = Vec::new();
            for m in test_lowered.drain(..) {
                test_lcs.push(m.test_class);
                test_lcs.extend(m.inner_classes);
                constants.push(m.constants);
            }
            // A record Array at a Relation-typed parameter, restated as
            // the Relation over those records — BEFORE the scope
            // lowering, which is what turns the `M.where` it writes
            // into a seeded Relation. See the module.
            crate::lower::records_to_relation_arg::rewrite_test_classes(&mut test_lcs, app);
            library::apply_scope_lowering(&mut test_lcs, app);
            // A route-helper argument as the helper's SIGNATURE takes
            // it, as app bodies get it: a String-typed segment (a slug,
            // or one typed by its `scope defaults:` text) takes
            // `id.to_s`, not the Integer `project_route_helper_ids`
            // left. campfire's `user_profile_url(users(:jason))` reached
            // `?String user_id` as an Integer, and Spinel refused the
            // contradicted seed.
            library::apply_test_route_param_lowering(&mut test_lcs, app);
            // `1.minute.ago` in a class a test file carries (campfire's
            // `PushServiceTestHelper.sign`), as library classes get it.
            library::apply_duration_lowering(&mut test_lcs, app);
            // A test class nests under the class it tests
            // (`class User … class BotTest`), which shadows exactly as
            // the model-side concern does: campfire's
            // `User::BotTest#test_deliver_message_by_webhook` names
            // `Bot::WebhookJob`, and inside `User` that is `User::Bot`,
            // whose `WebhookJob` does not exist. Same pass, same guard.
            library::apply_constant_rooting(
                &mut test_lcs,
                app,
                library::RootingScope::AppAndRuntime,
            );
            let mut it = test_lcs.into_iter();
            test_lowered = constants
                .into_iter()
                .zip(inner_counts)
                .map(|(constants, inner_count)| crate::lower::test_module_to_library::LoweredTestModule {
                    test_class: it.next().expect("one lowered class per test module"),
                    inner_classes: it.by_ref().take(inner_count).collect(),
                    constants,
                })
                .collect();
        }
        // Fixture classes (`ArticlesFixtures`, etc.) live at
        // `test/fixtures/<plural>.rb` — outside the model/controller
        // require-resolution paths the library emitter knows. Pass them
        // as synthesized siblings so any test body that references one
        // gets an explicit `require_relative "../fixtures/<plural>"`.
        let fixture_siblings: Vec<(String, String)> = fixture_lcs
            .iter()
            .map(|lc| {
                let name = lc.name.0.as_str().to_string();
                let stem = fixture_file_stem(&name);
                (name, format!("test/fixtures/{stem}"))
            })
            .collect();
        // Explicit reset+fixture-load sequence used by the autorun
        // shim. Mirrors Crystal's `test_setup.cr` (which emits a static
        // `RoundhouseTest.fixture_loaders = [-> { ArticlesFixtures.
        // _fixtures_load!; nil }, …]`). The dynamic `Object.constants`
        // walk that `FixtureLoader.load_all!` uses under CRuby is not
        // reachable under spinel-AOT; materializing the list at emit
        // time is the AOT-friendly analog.
        let mut reset_lines: Vec<String> = truncate_lines.clone();
        for lc in &fixture_lcs {
            reset_lines.push(format!("{}._fixtures_load!", lc.name.0.as_str()));
        }
        // Two test classes can flatten to one stem: campfire's
        // `ActionTextAttachmentTest` (test/models) and
        // `ActionText::AttachmentTest` (test/lib/rails_ext) are both
        // `action_text_attachment`, and the second written would
        // silently replace the first. A namespaced class whose stem
        // is taken spells its `::` as `__` instead — decided from the
        // whole set, so the outcome does not depend on emit order.
        let stem_counts: crate::det::HashMap<String, usize> = test_lowered
            .iter()
            .map(|l| test_file_stem(l.test_class.name.0.as_str()))
            .fold(crate::det::HashMap::default(), |mut m, s| {
                *m.entry(s).or_insert(0) += 1;
                m
            });
        let out_path_of = |lc: &LibraryClass| {
            let class_name = lc.name.0.as_str();
            let mut stem = test_file_stem(class_name);
            if stem_counts.get(&stem).copied().unwrap_or(0) > 1 && class_name.contains("::") {
                stem = class_name
                    .strip_suffix("Test")
                    .unwrap_or(class_name)
                    .split("::")
                    .map(crate::naming::snake_case)
                    .collect::<Vec<_>>()
                    .join("__");
            }
            PathBuf::from(format!("test/{}/{stem}_test.rb", test_subdir(lc)))
        };
        // A test class may subclass another the app defines (a base in
        // test_helper.rb: `class QueryHelperTest <
        // GemCompat::TestCase`). Its file has to be loaded first.
        let test_paths: crate::det::HashMap<&str, PathBuf> = test_lowered
            .iter()
            .map(|l| (l.test_class.name.0.as_str(), out_path_of(&l.test_class)))
            .collect();
        let test_parents: crate::det::HashSet<&str> = test_lowered
            .iter()
            .filter_map(|l| l.test_class.parent.as_ref().map(|p| p.0.as_str()))
            .collect();
        let controller_stems: crate::det::HashMap<&str, String> = app
            .controllers
            .iter()
            .map(|c| (c.name.0.as_str(), crate::naming::underscore(c.name.0.as_str())))
            .collect();
        // Collect constant references per test file so CRuby test files can
        // require lazily-loaded controllers (e.g. `Api::V1::BoardCommentsController::LIMIT`)
        // and sibling test classes (e.g. `BoardCardTemplateTest::TEMPLATE`) split
        // from the same source file.
        let mut sibling_test_deps: Vec<Vec<String>> = Vec::with_capacity(test_lowered.len());
        let mut controller_deps: Vec<Vec<String>> = Vec::with_capacity(test_lowered.len());
        let mut test_required_by_sibling: crate::det::HashSet<String> = crate::det::HashSet::default();
        for lowered in &test_lowered {
            let class_name = lowered.test_class.name.0.as_str();
            let parent_name = lowered.test_class.parent.as_ref().map(|p| p.0.as_str());
            let mut sibs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            let mut ctls: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            if cruby {
                collect_test_extra_requires(
                    lowered,
                    class_name,
                    parent_name,
                    &test_paths,
                    &controller_stems,
                    &mut sibs,
                    &mut ctls,
                );
            }
            for s in &sibs {
                test_required_by_sibling.insert(s.clone());
            }
            sibling_test_deps.push(sibs.into_iter().collect());
            controller_deps.push(ctls.into_iter().collect());
        }
        for (idx, lowered) in test_lowered.iter().enumerate() {
            let lc = &lowered.test_class;
            let class_name = lc.name.0.as_str();
            let out_path = test_paths[class_name].clone();
            // Map both `ActiveSupport::TestCase` (Rails app tests) and
            // `Minitest::Test` (framework's own tests) to roundhouse-
            // owned `TestBase` (defined in test_helper.rb). Insulates
            // emitted tests from Minitest's class hierarchy —
            // assert_*/refute_* are already inlined as `raise` by the
            // inline_assertions lowerer, and the per-test shim
            // replaces Minitest's autorun. The zero-arg `X.new` the
            // shim emits requires this rewrite: `Minitest::Test#
            // initialize(name)` requires a method-name argument, so
            // inheriting from it directly breaks the shim under
            // CRuby. Ruby-target-specific rewrite, lives here rather
            // than in the lowerer.
            let mut lc_for_emit = lc.clone();
            if matches!(
                &lc.parent,
                Some(p) if p.0.as_str() == "ActiveSupport::TestCase"
                    || p.0.as_str() == "Minitest::Test"
            ) {
                lc_for_emit.parent = Some(crate::ident::ClassId(
                    crate::ident::Symbol::from("TestBase"),
                ));
            }
            let test_rb_path = out_path.clone();
            // When the test class declares both `def self.foo` helpers and
            // class-body constants (e.g. `VSP = elf.freeze`), emit the class
            // helpers BEFORE the constants so constant initializers can call
            // them at load time.
            let class_helpers: Vec<crate::dialect::MethodDef> = if !lowered.constants.is_empty()
                && lc_for_emit.methods().any(|m| m.receiver == crate::dialect::MethodReceiver::Class)
            {
                let mut cls = Vec::new();
                let mut rest = Vec::new();
                for m in lc_for_emit.take_methods() {
                    if m.receiver == crate::dialect::MethodReceiver::Class {
                        cls.push(m);
                    } else {
                        rest.push(m);
                    }
                }
                lc_for_emit.set_methods(rest);
                cls
            } else {
                Vec::new()
            };
            let mut emitted = library::emit_library_class_decl_with_synthesized(
                &lc_for_emit,
                app,
                out_path,
                &fixture_siblings,
            );
            // Class-body constant assignments (`TABLE = [...]`) go back
            // INSIDE the class, at the top of its body — the source's
            // own scope. They used to hoist to file scope so bare-name
            // reads in test methods resolved, which CRuby's lexical
            // lookup allows; it also made every one of them a
            // TOP-LEVEL constant, and campfire's vips_loader_policy_test
            // declares `SVG = "<svg …>"` where `runtime/gem_facades.rb`
            // already has `module SVG` — a reassignment warning on CRuby
            // and "SVG is not a module" on spinel, which refused the
            // whole file. Inside the class, a bare read in a method of
            // that class resolves lexically to the class's own constant
            // first, on both runtimes, and a name the file shares with
            // the runtime is no longer a collision.
            let tm_opt = app.test_modules.iter().find(|tm| tm.name == lc.name);
            let mut nested_block = String::new();
            let mut nested_names: crate::det::HashSet<String> = crate::det::HashSet::default();
            // Inner classes (declared inside the test class body in
            // Ruby — `class Validatable; include …; end` inside
            // ValidationsTest) hoist to file scope above the test
            // class body on strict targets. On CRuby, body-declared
            // non-module classes stay nested inside the test class body
            // so lexical constant lookup (`Reply` inside `FakeSlack`)
            // and qualified class names (`TokenCacheTest::CodedError`)
            // match Ruby.
            let mut companion_block = String::new();
            if !lowered.inner_classes.is_empty() {
                let extra_inner_classes: Vec<&LibraryClass> = lowered
                    .inner_classes
                    .iter()
                    .any(|c| c.name.0.as_str().contains("::"))
                    .then(|| {
                        std::iter::once(&lc_for_emit)
                            .chain(lowered.inner_classes.iter())
                            .collect()
                    })
                    .unwrap_or_default();
                let classes_for_inner =
                    library::ClassScope::with_extra(&app.library_classes, &extra_inner_classes);
                for inner in &lowered.inner_classes {
                    let inner_stem = format!("{}_inner.rb", test_file_stem(inner.name.0.as_str()));
                    let inner_rbs_path = PathBuf::from("test").join(&inner_stem);
                    // Emit the spliced inner class relative to the test file's actual directory
                    // (`test/models/`, `test/controllers/`, …) so `__dir__` / `SOURCE_FILE_PATH`
                    // expansions inside spliced test helpers resolve from the enclosing test file.
                    let inner_rb_path = test_rb_path
                        .parent()
                        .unwrap_or(std::path::Path::new("test"))
                        .join(&inner_stem);
                    let inner_emitted = library::emit_library_class_decl_with_synthesized_in(
                        inner,
                        app,
                        classes_for_inner,
                        inner_rb_path,
                        &fixture_siblings,
                    );
                    let stripped = strip_require_headers(&inner_emitted.content);
                    let root_name = inner.name.0.as_str().split("::").next().unwrap_or("");
                    let keep_nested = cruby
                        && !inner.is_module
                        && tm_opt.is_some_and(|tm| {
                            tm.body_classes.iter().any(|b| b.0.as_str() == root_name)
                                && !tm.prepends.iter().any(|(_, m, _)| m == &inner.name)
                        });
                    if keep_nested {
                        nested_names.insert(inner.name.0.as_str().to_string());
                        for line in stripped.lines() {
                            if line.is_empty() {
                                nested_block.push('\n');
                            } else {
                                nested_block.push_str("  ");
                                nested_block.push_str(line);
                                nested_block.push('\n');
                            }
                        }
                        nested_block.push('\n');
                    } else {
                        companion_block.push_str(&stripped);
                        companion_block.push('\n');
                    }
                    // RBS sidecar for the inner class. Its `.rb` body is
                    // spliced into the test file above (no standalone
                    // `.rb`), but RBS matches classes by name globally,
                    // so a standalone `sig/test/<stem>_inner.rbs` applies
                    // to the spliced `Article`. Without it spinel infers
                    // the stand-in's `[]` itself and mis-compiles the
                    // heterogeneous `Integer | String` return as one C
                    // type (matz/spinel#1255).
                    files.push(library::emit_rbs_sidecar(inner, app, &inner_rbs_path));
                }
                // `Bid.prepend(BidHooks)` from the test class body, after
                // the modules it names: the model keeps them for the run,
                // as it does when Rails loads the class body.
                if let Some(tm) = tm_opt {
                    for (model, module, _) in &tm.prepends {
                        writeln!(companion_block, "{}.prepend({})", model.0.as_str(), module.0.as_str()).unwrap();
                    }
                    if !tm.prepends.is_empty() {
                        companion_block.push('\n');
                    }
                }
            }
            // Class-body constant assignments (`TABLE = [...]`) go back
            // INSIDE the test class, at the top of its body — BEFORE
            // splicing top-level companion classes ahead of it so
            // `splice_after_class_header` always targets the test class
            // header itself. When CRuby also nests body classes inside
            // the test class, keep constants ahead of nested classes
            // unless a constant value references one of them.
            let mut consts_block = String::new();
            let mut consts_ref_nested = false;
            if !lowered.constants.is_empty() {
                if !class_helpers.is_empty() {
                    let mut helper_lc = lc_for_emit.clone();
                    helper_lc.set_methods(class_helpers.clone());
                    helper_lc.clear_includes();
                    helper_lc.take_constants();
                    let helper_emitted = library::emit_library_class_decl_with_synthesized(
                        &helper_lc,
                        app,
                        test_rb_path.clone(),
                        &fixture_siblings,
                    );
                    let stripped = strip_require_headers(&helper_emitted.content);
                    let lines: Vec<&str> = stripped.trim_end().lines().collect();
                    let start = lines
                        .iter()
                        .position(|l| {
                            let t = l.trim_start();
                            !t.is_empty() && !t.starts_with('#')
                        })
                        .unwrap_or(0);
                    let open_count = lines[start..]
                        .iter()
                        .take_while(|line| {
                            let t = line.trim_start();
                            t.starts_with("module ") || t.starts_with("class ")
                        })
                        .count();
                    let body_start = start + open_count;
                    let body_end = lines.len().saturating_sub(open_count);
                    let extra_indent = "  ".repeat(open_count.saturating_sub(1));
                    if open_count > 0 && body_start < body_end {
                        for line in &lines[body_start..body_end] {
                            let dedented = line.strip_prefix(extra_indent.as_str()).unwrap_or(line);
                            consts_block.push_str(dedented);
                            consts_block.push('\n');
                        }
                        consts_block.push('\n');
                    }
                }
                for (name, value) in &lowered.constants {
                    let value_s = expr::with_emitted_file(&test_rb_path, || {
                        super::ruby::expr::emit_expr(value)
                    });
                    if !nested_names.is_empty()
                        && nested_names.iter().any(|n| value_s.contains(n.as_str()))
                    {
                        consts_ref_nested = true;
                    }
                    writeln!(consts_block, "  {} = {}", name.as_str(), value_s).unwrap();
                }
                consts_block.push('\n');
            }
            let leaf = class_name.rsplit("::").next().unwrap_or(class_name);
            if consts_ref_nested {
                if !consts_block.is_empty() {
                    emitted.content = splice_after_class_header(&emitted.content, &consts_block, leaf);
                }
                if !nested_block.is_empty() {
                    emitted.content = splice_after_class_header(&emitted.content, &nested_block, leaf);
                }
            } else {
                if !nested_block.is_empty() {
                    emitted.content = splice_after_class_header(&emitted.content, &nested_block, leaf);
                }
                if !consts_block.is_empty() {
                    emitted.content = splice_after_class_header(&emitted.content, &consts_block, leaf);
                }
            }
            // Splice top-level companions ahead of the main class body
            // but after the file-level `require_relative` headers
            // produced by `emit_library_class_decl_with_synthesized`.
            if !companion_block.is_empty() {
                emitted.content = splice_after_requires(&emitted.content, &companion_block);
            }
            // Test files need the bootstrap (minitest/autorun + runtime
            // requires + adapter setup) before any model require resolves;
            // prepend the require before the body-derived require headers.
            //
            // Also prepend explicit `require_relative` for every fixture
            // file. Test_helper's `FixtureLoader.load_all!` walks
            // `Object.constants` for `*Fixtures` modules; under spinel
            // AOT (no dynamic `Dir[…]` + `require`), each fixture must be
            // statically required from somewhere in the require chain
            // that spinel follows from the test file root. Injecting at
            // every test file guarantees coverage regardless of which
            // fixtures the body itself names.
            let mut preamble = String::from("require_relative \"../test_helper\"\n");
            if let Some(parent_path) = lc.parent.as_ref().and_then(|p| test_paths.get(p.0.as_str())) {
                let rel = parent_path.strip_prefix("test").unwrap_or(parent_path).with_extension("");
                writeln!(preamble, "require_relative \"../{}\"", rel.display()).unwrap();
            }
            for sib_name in &sibling_test_deps[idx] {
                if let Some(sib_path) = test_paths.get(sib_name.as_str()) {
                    let rel = sib_path.strip_prefix("test").unwrap_or(sib_path).with_extension("");
                    writeln!(preamble, "__rh_prev_sib = $__rh_loading_sibling_test").unwrap();
                    writeln!(preamble, "$__rh_loading_sibling_test = true").unwrap();
                    writeln!(preamble, "begin").unwrap();
                    writeln!(preamble, "  require_relative \"../{}\"", rel.display()).unwrap();
                    writeln!(preamble, "ensure").unwrap();
                    writeln!(preamble, "  $__rh_loading_sibling_test = __rh_prev_sib").unwrap();
                    writeln!(preamble, "end").unwrap();
                }
            }
            for ctl_stem in &controller_deps[idx] {
                writeln!(preamble, "require_relative \"../../app/controllers/{ctl_stem}\"").unwrap();
            }
            for (_, anchor) in &fixture_siblings {
                // Test files live at `test/{models,controllers}/…`,
                // fixture anchors at `test/fixtures/<stem>`, so the
                // relative path from a test file's dir is always
                // `../fixtures/<stem>`.
                let stem = anchor
                    .strip_prefix("test/fixtures/")
                    .unwrap_or(anchor.as_str());
                writeln!(preamble, "require_relative \"../fixtures/{stem}\"").unwrap();
            }
            if cruby
                && let Some(tm) = tm_opt
            {
                if !tm.file_requires.is_empty() {
                    let depth = emitted.path.parent().map(|p| p.components().count()).unwrap_or(0);
                    let prefix = "../".repeat(depth);
                    for req in &tm.file_requires {
                        writeln!(preamble, "require_relative \"{prefix}{req}\"").unwrap();
                    }
                }
                for req in &tm.gem_requires {
                    let root_name = req.split('/').next().unwrap_or(req.as_str());
                    let allowed = root_name == "puma"
                        || app
                            .gem_lock
                            .as_ref()
                            .is_some_and(|lock| lock.has(root_name));
                    let req_line = format!("require \"{req}\"");
                    if allowed && !emitted.content.contains(&req_line) && !preamble.contains(&req_line) {
                        writeln!(preamble, "{req_line}").unwrap();
                    }
                }
            }
            emitted.content = format!("{preamble}{}", emitted.content);
            if cruby
                && let Some(tm) = app.test_modules.iter().find(|tm| tm.name == lc.name)
                && !tm.top_level_loads.is_empty()
            {
                let mut loads_block = String::new();
                for load_expr in &tm.top_level_loads {
                    let line = expr::with_emitted_file(&test_rb_path, || {
                        super::ruby::expr::emit_expr(load_expr)
                    });
                    writeln!(loads_block, "{line}").unwrap();
                }
                loads_block.push('\n');
                emitted.content = splice_after_requires(&emitted.content, &loads_block);
            }
            // A base with no tests of its own is loaded by its subclasses'
            // files; a driver there would report on it once per require.
            let is_bare_base = test_parents.contains(class_name)
                && lowered.test_class.methods().all(|m| !m.name.as_str().starts_with("test_"));
            if !is_bare_base {
                let guard_as_main = cruby && test_required_by_sibling.contains(class_name);
                emitted.content.push_str(&render_autorun_shim(
                    &lc_for_emit,
                    &reset_lines,
                    cruby,
                    guard_as_main,
                    app.executor_around_test_case,
                ));
            }
            let rbs_path = emitted.path.clone();
            files.push(emitted);
            // RBS sidecar for the test class — describes the test
            // methods' (untyped, () -> void) signatures plus any
            // inferred helpers. No preamble / autorun shim — RBS is
            // pure type info, the runtime bootstrap doesn't apply.
            if !class_helpers.is_empty() {
                lc_for_emit.add_methods(class_helpers);
            }
            files.push(library::emit_rbs_sidecar(&lc_for_emit, app, &rbs_path));
        }
    }

    // `app/models.rb` aggregator — loads every emitted app/models/*.rb.
    // Model files carry requires only for their LOAD-time deps
    // (superclass, includes, class-body constant refs); method-body
    // references between them resolve because main.rb / test_helper.rb
    // require this file before any dispatch (see the edge
    // classification in `library::emit_library_class_decl_with_
    // synthesized`). Emitted here so every consumer of `emit_spinel`
    // (the toolchain scratch trees included) satisfies those
    // unconditional requires; the project pipeline regenerates it
    // after `emit_library` adds the ingested support classes
    // (`apply_models_aggregator`).
    let mut model_anchors: Vec<String> = files
        .iter()
        .filter_map(|f| {
            let p = f.path.to_str()?;
            if p.starts_with("app/models/") && p.ends_with(".rb") {
                Some(p.strip_suffix(".rb").unwrap().strip_prefix("app/").unwrap().to_string())
            } else {
                None
            }
        })
        .collect();
    model_anchors.sort();
    let mut aggregator = String::from(
        "# Loads every model/support class under app/models/. Generated\n\
         # from the emitted tree (see emit_spinel / apply_models_aggregator).\n\
         # Each file requires its own LOAD-time deps (superclass, includes,\n\
         # class-body constants), so the order here is only for legibility;\n\
         # method-body references between these files rely on this\n\
         # aggregator having run by dispatch time.\n",
    );
    for anchor in &model_anchors {
        writeln!(aggregator, "require_relative {anchor:?}").unwrap();
    }
    files.push(EmittedFile {
        path: PathBuf::from("app/models.rb"),
        content: aggregator,
    });

    files
}

/// Render RBS for a `LibraryFunction` group without emitting the .rb.
/// Used by `emit_spinel` for files whose .rb emit has custom
/// post-processing (e.g. `config/routes.rb`'s require-header
/// prepend) — the .rb flows through the bespoke path while the
/// `.rbs` is derived once from the same lowered functions.
fn rbs_only_from_funcs(
    funcs: &[crate::dialect::LibraryFunction],
    rb_path: PathBuf,
) -> Vec<EmittedFile> {
    if funcs.is_empty() {
        return Vec::new();
    }
    vec![library::emit_rbs_sidecar_from_funcs(funcs, &rb_path)]
}

/// Explicit per-test driver appended to each emitted test file.
/// Materializes the `reset → fixture-load → setup → test_X →
/// teardown` lifecycle for every `test_*` instance method in `lc`.
/// Replaces Minitest's at_exit autorun (not reachable under spinel-
/// AOT; would double-run with the shim under CRuby). See
/// spinel-AOT.
///
/// `reset_lines` carries pre-rendered `<Model>._adapter_truncate` +
/// `<X>Fixtures._fixtures_load!` lines (materialized once per emit;
/// see the caller in emit_spinel_with). Inlined rather than calling
/// `SchemaSetup.reset!` because the latter delegates to
/// `FixtureLoader.load_all!`, which walks `Object.constants`
/// dynamically — not reachable under spinel-AOT.
///
/// EVERY test runs, and a failing one does not take the rest of the
/// file with it. The straight-line form this replaced reported only a
/// file's FIRST failing test, which made the campfire suite 52
/// booleans over 240 tests — a file one wall from green and a file ten
/// walls from green were the same row, so a first-error histogram
/// ranked work by what fails FIRST rather than by what BLOCKS (two
/// consecutive mis-ranked probes; see the coverage-ladder notes).
///
/// Both contracts of the old shape survive:
///   * an all-green run prints EXACTLY `<Class>: <N> tests passed`,
///     which is what `project.rs`'s `.expected` snapshots pin;
///   * any failure still exits nonzero (the trailing `raise`), which
///     `make spinel-test` consumes as a fail signal.
///
/// `setup` runs inside the guard (minitest reports a setup error
/// against the test); `teardown` runs outside it so it fires whether
/// or not the body raised, and a raise from teardown itself still
/// aborts the file rather than being swallowed.
fn collect_test_extra_requires(
    lowered: &crate::lower::test_module_to_library::LoweredTestModule,
    self_class: &str,
    parent_class: Option<&str>,
    test_paths: &crate::det::HashMap<&str, PathBuf>,
    controller_stems: &crate::det::HashMap<&str, String>,
    sibs: &mut std::collections::BTreeSet<String>,
    ctls: &mut std::collections::BTreeSet<String>,
) {
    fn walk(
        expr: &crate::expr::Expr,
        self_class: &str,
        parent_class: Option<&str>,
        test_paths: &crate::det::HashMap<&str, PathBuf>,
        controller_stems: &crate::det::HashMap<&str, String>,
        include_siblings: bool,
        sibs: &mut std::collections::BTreeSet<String>,
        ctls: &mut std::collections::BTreeSet<String>,
    ) {
        if let crate::expr::ExprNode::Const { path } = &*expr.node {
            let segs: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
            let mut prefix = String::new();
            for (i, seg) in segs.iter().enumerate() {
                if i > 0 {
                    prefix.push_str("::");
                }
                prefix.push_str(seg);
                if let Some(stem) = controller_stems.get(prefix.as_str()) {
                    ctls.insert(stem.clone());
                }
                if include_siblings
                    && prefix.as_str() != self_class
                    && parent_class != Some(prefix.as_str())
                    && test_paths.contains_key(prefix.as_str())
                {
                    sibs.insert(prefix.clone());
                }
            }
        }
        expr.node.for_each_child(&mut |c| {
            walk(c, self_class, parent_class, test_paths, controller_stems, include_siblings, sibs, ctls)
        });
    }
    // Load-time class constants may reference both controllers and sibling split
    // test classes (`TEMPLATE = BaseTest::TEMPLATE`). Method bodies only add
    // controller requires so a method-only cross-reference between two test
    // classes never introduces a load-time require cycle.
    for (_, value) in &lowered.constants {
        walk(value, self_class, parent_class, test_paths, controller_stems, true, sibs, ctls);
    }
    for m in lowered.test_class.methods() {
        walk(&m.body, self_class, parent_class, test_paths, controller_stems, false, sibs, ctls);
    }
    for inner in &lowered.inner_classes {
        for (_, value) in inner.constants() {
            walk(value, self_class, parent_class, test_paths, controller_stems, true, sibs, ctls);
        }
        for m in inner.methods() {
            walk(&m.body, self_class, parent_class, test_paths, controller_stems, false, sibs, ctls);
        }
    }
}

fn render_autorun_shim(
    lc: &LibraryClass,
    reset_lines: &[String],
    cruby: bool,
    guard_as_main: bool,
    executor_around_test_case: bool,
) -> String {
    let class_name = lc.name.0.as_str();
    let test_methods: Vec<&str> = lc
        .methods()
        .filter(|m| matches!(m.receiver, MethodReceiver::Instance))
        .map(|m| m.name.as_str())
        .filter(|n| n.starts_with("test_"))
        .collect();

    let mut s = String::from(
        "\n# Spinel AOT autorun shim — see emit/ruby.rs::render_autorun_shim.\n",
    );
    // An Integer counter and per-failure `puts`, deliberately: no
    // array accumulator and no block in the runner, so that loop leans
    // on nothing beyond `begin/rescue`, `+`, `to_s` and string
    // concatenation. The fixture-transaction wrapper is a method: its
    // block sits in a `def`, the shape spinel already compiles in
    // lowered test bodies.
    //
    // Rails' `use_transactional_tests` (default true) runs the example
    // inside a non-joinable transaction, so each `save`/`destroy` is a
    // SAVEPOINT. `TestBase.use_transactional_tests` is that default; a
    // class that sets the flag false overrides the class method.
    //
    // Only an app suite has fixture reset lines, and only that suite
    // loads the helper that defines the method. Spinel rejects the call
    // when no class in the program defines it; `respond_to?` does not
    // make the reference optional. A framework file has nothing to reset
    // and no such method, so it calls the example directly.
    let transactional = !reset_lines.is_empty();
    if transactional && !test_methods.is_empty() {
        writeln!(s, "class {class_name}").unwrap();
        for tm in &test_methods {
            writeln!(s, "  def __txn_{tm}").unwrap();
            writeln!(s, "    if self.class.use_transactional_tests").unwrap();
            writeln!(s, "      ActiveRecord::Base.transaction(joinable: false) do").unwrap();
            writeln!(s, "        __failed_in_body = false").unwrap();
            writeln!(s, "        begin").unwrap();
            writeln!(s, "          setup").unwrap();
            writeln!(s, "          {tm}").unwrap();
            writeln!(s, "        rescue Exception => __e").unwrap();
            writeln!(s, "          __failed_in_body = true").unwrap();
            writeln!(s, "          begin").unwrap();
            writeln!(s, "            teardown").unwrap();
            writeln!(s, "          rescue Exception").unwrap();
            writeln!(s, "          end").unwrap();
            writeln!(s, "          raise __e").unwrap();
            writeln!(s, "        end").unwrap();
            writeln!(s, "        teardown unless __failed_in_body").unwrap();
            writeln!(s, "        raise ActiveRecord::Rollback").unwrap();
            writeln!(s, "      end").unwrap();
            writeln!(s, "    else").unwrap();
            writeln!(s, "      __failed_in_body = false").unwrap();
            writeln!(s, "      begin").unwrap();
            writeln!(s, "        setup").unwrap();
            writeln!(s, "        {tm}").unwrap();
            writeln!(s, "      rescue Exception => __e").unwrap();
            writeln!(s, "        __failed_in_body = true").unwrap();
            writeln!(s, "        begin").unwrap();
            writeln!(s, "          teardown").unwrap();
            writeln!(s, "        rescue Exception").unwrap();
            writeln!(s, "        end").unwrap();
            writeln!(s, "        raise __e").unwrap();
            writeln!(s, "      end").unwrap();
            writeln!(s, "      teardown unless __failed_in_body").unwrap();
            writeln!(s, "    end").unwrap();
            writeln!(s, "  end").unwrap();
        }
        writeln!(s, "end").unwrap();
    }
    if guard_as_main {
        writeln!(s, "unless $__rh_loading_sibling_test").unwrap();
    }
    writeln!(s, "__failed = 0").unwrap();
    writeln!(s, "__skipped = 0").unwrap();
    if cruby && transactional {
        writeln!(s, "__fixtures_dirty = true").unwrap();
        writeln!(s, "__last_clean_write_epoch = nil").unwrap();
    }
    for tm in &test_methods {
        // Zero-arg `.new` — mirrors Crystal's `@type.new.test_X` shape.
        // Spinel doesn't propagate inherited `Minitest::Test#
        // initialize(name)` to subclasses, and the @name slot isn't
        // used by any assertion the lowered tests reach, so dropping
        // it is safe.
        writeln!(s, "__t = {class_name}.new").unwrap();
        writeln!(s, "__ok = true").unwrap();
        if cruby {
            writeln!(s, "__ran_body = false").unwrap();
            writeln!(s, "__did_skip = false").unwrap();
            writeln!(s, "__did_fail = false").unwrap();
            if transactional {
                writeln!(s, "__ran_txn = false").unwrap();
            }
            let wrap_query_cache = transactional && executor_around_test_case;
            writeln!(s, "__run_one = -> {{").unwrap();
            writeln!(s, "  __ran_body = true").unwrap();
            // Rails wraps every ActiveSupport::TestCase example in
            // `Rails.application.executor` when `executor_around_test_case` is
            // enabled (`config.load_defaults >= 7.0`), which keeps the ActiveRecord
            // query cache active for the duration of the test (auto-cleared on SQL
            // writes / release_connection and torn down on exit).
            if wrap_query_cache {
                writeln!(s, "  __qc_was = defined?(Db) && Db.respond_to?(:query_cache_enabled?) && Db.query_cache_enabled?").unwrap();
                writeln!(s, "  Db.query_cache_begin if !__qc_was && defined?(Db) && Db.respond_to?(:query_cache_begin)").unwrap();
                writeln!(s, "  begin").unwrap();
            }
            writeln!(s, "begin").unwrap();
            if transactional {
                writeln!(s, "  __ran_txn = true").unwrap();
                writeln!(s, "  __t.__txn_{tm}").unwrap();
            } else {
                writeln!(s, "  __t.setup").unwrap();
                writeln!(s, "  __t.{tm}").unwrap();
            }
            writeln!(s, "rescue Exception => __e").unwrap();
            writeln!(s, "  if __e.class.name == \"TestSkipped\"").unwrap();
            writeln!(s, "    __ok = false").unwrap();
            writeln!(s, "    __did_skip = true").unwrap();
            writeln!(s, "    __skipped = __skipped + 1").unwrap();
            writeln!(s, "    puts {:?} + __e.message", format!("SKIP {class_name}#{tm}: ")).unwrap();
            writeln!(s, "  else").unwrap();
            writeln!(s, "    __ok = false").unwrap();
            writeln!(s, "    __did_fail = true").unwrap();
            writeln!(s, "    __failed = __failed + 1").unwrap();
            writeln!(s, "    puts {:?} + __e.message", format!("FAIL {class_name}#{tm}: ")).unwrap();
            write_failure_origin(&mut s);
            writeln!(s, "  end").unwrap();
            writeln!(s, "end").unwrap();
            if transactional {
                writeln!(s, "unless __ran_txn").unwrap();
            }
            writeln!(s, "begin").unwrap();
            writeln!(s, "  __t.teardown").unwrap();
            writeln!(s, "rescue Exception => __e").unwrap();
            writeln!(s, "  if !__did_fail").unwrap();
            writeln!(s, "    __skipped = __skipped - 1 if __did_skip").unwrap();
            writeln!(s, "    __ok = false").unwrap();
            writeln!(s, "    __did_fail = true").unwrap();
            writeln!(s, "    __failed = __failed + 1").unwrap();
            writeln!(
                s,
                "    puts {:?} + __e.message",
                format!("FAIL {class_name}#{tm}: ")
            )
            .unwrap();
            write_failure_origin(&mut s);
            writeln!(s, "  end").unwrap();
            writeln!(s, "end").unwrap();
            if transactional {
                writeln!(s, "end").unwrap();
            }
            if wrap_query_cache {
                writeln!(s, "  ensure").unwrap();
                writeln!(s, "    Db.query_cache_end if !__qc_was && defined?(Db) && Db.respond_to?(:query_cache_end)").unwrap();
                writeln!(s, "  end").unwrap();
            }
            writeln!(s, "}}").unwrap();
            writeln!(s, "begin").unwrap();
            if !reset_lines.is_empty() {
                if transactional {
                    writeln!(s, "  if __fixtures_dirty || (!__last_clean_write_epoch.nil? && defined?(Db) && Db.respond_to?(:_non_txn_write_epoch) && Db._non_txn_write_epoch != __last_clean_write_epoch)").unwrap();
                    writeln!(s, "    FixtureLoader.with_foreign_keys_deferred do").unwrap();
                    for line in reset_lines {
                        writeln!(s, "      {line}").unwrap();
                    }
                    writeln!(s, "    end").unwrap();
                    writeln!(s, "    __fixtures_dirty = false").unwrap();
                    writeln!(s, "    __last_clean_write_epoch = (defined?(Db) && Db.respond_to?(:_non_txn_write_epoch)) ? Db._non_txn_write_epoch : nil").unwrap();
                    writeln!(s, "  elsif defined?(FixtureLoader) && FixtureLoader.respond_to?(:clear_caches!)").unwrap();
                    writeln!(s, "    FixtureLoader.clear_caches!").unwrap();
                    writeln!(s, "  end").unwrap();
                } else {
                    writeln!(s, "  FixtureLoader.with_foreign_keys_deferred do").unwrap();
                    for line in reset_lines {
                        writeln!(s, "    {line}").unwrap();
                    }
                    writeln!(s, "  end").unwrap();
                }
            }
            writeln!(s, "  if __t.respond_to?(:__rh_run_with)").unwrap();
            writeln!(s, "    __t.__rh_run_with(&__run_one)").unwrap();
            writeln!(s, "  else").unwrap();
            writeln!(s, "    __run_one.call").unwrap();
            writeln!(s, "  end").unwrap();
            writeln!(s, "  if !__ran_body && __ok").unwrap();
            writeln!(s, "    __ok = false").unwrap();
            writeln!(s, "    __did_fail = true").unwrap();
            writeln!(s, "    __failed = __failed + 1").unwrap();
            writeln!(
                s,
                "    puts {:?}",
                format!("FAIL {class_name}#{tm}: test body did not run")
            )
            .unwrap();
            writeln!(s, "  end").unwrap();
            writeln!(s, "rescue Exception => __e").unwrap();
            writeln!(s, "  if __e.class.name == \"TestSkipped\"").unwrap();
            writeln!(s, "    if !__did_skip && !__did_fail").unwrap();
            writeln!(s, "      __ok = false").unwrap();
            writeln!(s, "      __did_skip = true").unwrap();
            writeln!(s, "      __skipped = __skipped + 1").unwrap();
            writeln!(s, "      puts {:?} + __e.message", format!("SKIP {class_name}#{tm}: ")).unwrap();
            writeln!(s, "    end").unwrap();
            writeln!(s, "  elsif !__did_fail").unwrap();
            writeln!(s, "    __skipped = __skipped - 1 if __did_skip").unwrap();
            writeln!(s, "    __ok = false").unwrap();
            writeln!(s, "    __did_fail = true").unwrap();
            writeln!(s, "    __failed = __failed + 1").unwrap();
            writeln!(s, "    puts {:?} + __e.message", format!("FAIL {class_name}#{tm}: ")).unwrap();
            write_failure_origin(&mut s);
            writeln!(s, "  end").unwrap();
            if transactional {
                writeln!(s, "ensure").unwrap();
                writeln!(s, "  if !__ran_txn || !__t.class.use_transactional_tests || (__t.respond_to?(:run) && defined?(TestBase) && __t.method(:run).owner != TestBase) || (!__last_clean_write_epoch.nil? && defined?(Db) && Db.respond_to?(:_non_txn_write_epoch) && Db._non_txn_write_epoch != __last_clean_write_epoch) || (defined?(Db) && Db.respond_to?(:has_secondary_pools?) && Db.has_secondary_pools?)").unwrap();
                writeln!(s, "    __fixtures_dirty = true").unwrap();
                writeln!(s, "  end").unwrap();
            }
            writeln!(s, "end").unwrap();
        } else {
            if transactional {
                writeln!(s, "__ran_txn = false").unwrap();
            }
            writeln!(s, "begin").unwrap();
            // Truncate + fixture-load INSIDE the guard: they are this
            // shim's spelling of minitest's fixture setup, and a fixture
            // that fails to load is a per-test error in Rails. Outside
            // the guard it would abort the file and hide every test
            // behind it — the exact failure mode this shim exists to end.
            // Rails' fixture setup: loaded with referential integrity off, then checked. Not around an empty list: a framework test has nothing to reset and loads neither Db nor the helper.
            if !reset_lines.is_empty() {
                writeln!(s, "  FixtureLoader.with_foreign_keys_deferred do").unwrap();
                for line in reset_lines {
                    writeln!(s, "    {line}").unwrap();
                }
                writeln!(s, "  end").unwrap();
            }
            if transactional {
                writeln!(s, "  __ran_txn = true").unwrap();
                writeln!(s, "  __t.__txn_{tm}").unwrap();
            } else {
                writeln!(s, "  __t.setup").unwrap();
                writeln!(s, "  __t.{tm}").unwrap();
            }
            writeln!(s, "rescue Exception => __e").unwrap();
            writeln!(s, "  if __e.class.name == \"TestSkipped\"").unwrap();
            writeln!(s, "    __ok = false").unwrap();
            writeln!(s, "    __skipped = __skipped + 1").unwrap();
            writeln!(s, "    puts {:?} + __e.message", format!("SKIP {class_name}#{tm}: ")).unwrap();
            writeln!(s, "  else").unwrap();
            writeln!(s, "    __ok = false").unwrap();
            writeln!(s, "    __failed = __failed + 1").unwrap();
            writeln!(s, "    puts {:?} + __e.message", format!("FAIL {class_name}#{tm}: ")).unwrap();
            writeln!(s, "  end").unwrap();
            writeln!(s, "end").unwrap();
            if transactional {
                writeln!(s, "unless __ran_txn").unwrap();
            }
            writeln!(s, "begin").unwrap();
            writeln!(s, "  __t.teardown").unwrap();
            writeln!(s, "rescue Exception => __e").unwrap();
            writeln!(s, "  if __ok").unwrap();
            writeln!(s, "    __failed = __failed + 1").unwrap();
            writeln!(
                s,
                "    puts {:?} + __e.message",
                format!("FAIL {class_name}#{tm}: ")
            )
            .unwrap();
            writeln!(s, "  end").unwrap();
            writeln!(s, "end").unwrap();
            if transactional {
                writeln!(s, "end").unwrap();
            }
        }
    }
    let n = test_methods.len();
    writeln!(s, "if __failed > 0").unwrap();
    writeln!(
        s,
        "  raise {:?} + __failed.to_s + {:?}",
        format!("{class_name}: "),
        format!(" of {n} tests failed")
    )
    .unwrap();
    writeln!(s, "end").unwrap();
    // The skip count rides the ALL-GREEN line, because a file with
    // skips and no failures is the case the tally has to read: the
    // suite subtracts it from both the numerator and the denominator,
    // so a run on a host missing an optional library reports what it
    // actually checked. A file with no skips prints the line
    // `project.rs`'s `.expected` snapshots have always pinned, byte
    // for byte — the suffix appears only when there is something to
    // say.
    writeln!(s, "if __skipped > 0").unwrap();
    writeln!(
        s,
        "  puts {:?} + __skipped.to_s + {:?}",
        format!("{class_name}: "),
        " tests skipped"
    )
    .unwrap();
    writeln!(s, "end").unwrap();
    // The passed count is the test methods MINUS the skips, so the
    // line never claims a check that did not run. With no skips it is
    // the literal `project.rs`'s `.expected` snapshots pin, byte for
    // byte.
    writeln!(
        s,
        "puts {:?} + ({n} - __skipped).to_s + {:?}",
        format!("{class_name}: "),
        " tests passed"
    )
    .unwrap();
    if guard_as_main {
        writeln!(s, "end").unwrap();
    }
    s
}

/// The line the ruby and jruby trees add under each `FAIL`: the
/// exception's class and the frame it was raised in, with the emit
/// root stripped, so a clustered failure reads
/// `  at NameError app/models/leaf.rb:12:in 'Leaf#leaf'`.
///
/// The `FAIL` line itself carries the MESSAGE only, and a suite ranks
/// its walls by message, so "undefined method 'book' for an instance
/// of Integer" cannot be grouped by where it happened. This line
/// says where — and stays a SECOND line because parsers split the
/// `FAIL` line on its first `: `.
///
/// Written only for `cruby`: spinel AOT compiles this same shim text,
/// has no `Exception#backtrace`, and its tree stays byte-identical.
/// `Dir.pwd` is the emit root in every lane that runs these files —
/// `scripts/app-suite` cds into the tree first. Indentation is
/// the shim's 4-space one: both call sites are a rescue arm.
fn write_failure_origin(s: &mut String) {
    // `?` for a nil or empty backtrace: an exception built but never
    // raised has none.
    writeln!(s, "    __backtrace = __e.backtrace").unwrap();
    writeln!(s, "    __frame = \"?\"").unwrap();
    writeln!(s, "    if !__backtrace.nil? && !__backtrace.empty?").unwrap();
    writeln!(s, "      __frame = __backtrace[0]").unwrap();
    writeln!(s, "    end").unwrap();
    writeln!(s, "    __frame = __frame.delete_prefix(Dir.pwd + \"/\")").unwrap();
    // `.to_s`: a nameless exception class must not raise HERE, while a
    // raise is already being handled.
    writeln!(s, "    puts \"  at \" + __e.class.name.to_s + \" \" + __frame").unwrap();
}

/// Drop the leading `require_relative "..."` lines from an emitted
/// class file's content, leaving just the class body. Used when
/// splicing a companion class into a host file — the host already
/// emits its own require headers, and the companion's headers would
/// either duplicate or land in the wrong order.
fn strip_require_headers(content: &str) -> String {
    let lines = content.lines();
    let mut body_start = 0usize;
    let mut idx = 0usize;
    for line in content.lines() {
        idx += line.len() + 1;
        let trimmed = line.trim();
        if trimmed.starts_with("require_relative ") || trimmed.is_empty() {
            body_start = idx;
            continue;
        }
        break;
    }
    let _ = lines; // silence lint
    content[body_start..].to_string()
}

/// Insert `block` into `content` right after the trailing
/// `require_relative` headers (and the blank line that separates
/// them from the body). When `content` has no requires, the block
/// is prepended.
/// Insert `block` directly after the test class's `class … <` header
/// line — the first line of the class body — so a class-scoped
/// constant is declared before any method that reads it.
///
/// A namespaced test (`module Push; class SubscriptionTest < TestBase`)
/// has its header indented under the module, so the match is on the
/// trimmed line and the block takes the header's indentation. `block`'s
/// lines arrive at two spaces — the body indent of a top-level class.
fn splice_after_class_header(content: &str, block: &str, leaf_name: &str) -> String {
    let mut out = String::with_capacity(content.len() + block.len());
    let mut done = false;
    let target = format!("class {leaf_name}");
    let has_leaf = content.lines().any(|l| {
        let t = l.trim_start();
        t == target || t.starts_with(&format!("{target} ")) || t.starts_with(&format!("{target}<"))
    });
    for line in content.split_inclusive('\n') {
        out.push_str(line);
        let t = line.trim_start();
        let matches_header = if has_leaf {
            t.trim_end() == target || t.starts_with(&format!("{target} ")) || t.starts_with(&format!("{target}<"))
        } else {
            t.starts_with("class ")
        };
        if !done && matches_header {
            let indent = &line[..line.len() - line.trim_start().len()];
            for b in block.split_inclusive('\n') {
                if b.trim().is_empty() {
                    out.push_str(b);
                } else {
                    out.push_str(indent);
                    out.push_str(b);
                }
            }
            done = true;
        }
    }
    debug_assert!(done, "no class header to splice constants after:\n{content}");
    out
}

fn splice_after_requires(content: &str, block: &str) -> String {
    let mut split_at = 0usize;
    let mut idx = 0usize;
    let mut last_require_end = 0usize;
    for line in content.lines() {
        let line_end = idx + line.len() + 1;
        let trimmed = line.trim();
        if trimmed.starts_with("require_relative ") {
            last_require_end = line_end;
        } else if trimmed.is_empty() && last_require_end > 0 && last_require_end == idx {
            // Blank line directly after the last require — splice
            // after this blank so spacing reads naturally.
            split_at = line_end;
            break;
        } else if !trimmed.is_empty() {
            split_at = last_require_end;
            break;
        }
        idx = line_end;
    }
    if split_at == 0 {
        split_at = last_require_end;
    }
    if split_at == 0 {
        return format!("{block}\n{content}");
    }
    let (head, tail) = content.split_at(split_at);
    format!("{head}{block}\n{tail}")
}

/// `ArticlesFixtures` → `articles` (strip Fixtures suffix, snake_case).
/// Mirrors `typescript.rs:fixture_file_stem` so the emitted file path
/// reads naturally without redundant suffixes.
fn fixture_file_stem(class_name: &str) -> String {
    let stem = class_name.strip_suffix("Fixtures").unwrap_or(class_name);
    crate::naming::snake_case(stem)
}

/// Render `test/test_helper.rb`, substituting the source file's
/// `Object.constants.sort.each` + `Object.const_get` scan in
/// `FixtureLoader.load_all!` with explicit per-fixture calls. The
/// scan was a CRuby-only convenience (the spinel subset rejects
/// `Object.const_get` and `Object.constants`); we already know the
/// fixture set at emit time, so emit the explicit list and let the
/// source file keep the const_get fallback for hand-written non-emit
/// uses.
///
/// Class names are sorted alphabetically — the same ordering the
/// source-side scan used (which approximates parent-before-child for
/// the `Articles → Comments` belongs_to shape; topological ordering
/// is the principled fix once a fixture set exposes a non-alphabetic
/// dependency).
/// Render `test/test_helper.rb` for an emitted app.
///
/// The source file at `runtime/spinel/test/test_helper.rb` has to run
/// verbatim under the source-side `framework_ruby_tests_pass` gate,
/// where there is no app and no `main.rb` — so it carries a
/// blog-shaped stand-in for each of the three things that are really
/// per-app, and each is substituted here. Everything blog-specific in
/// this harness is one of these three; if a fourth appears, it belongs
/// here rather than in the source file.
///
///   1. the runtime require chain → `require_relative "../main"`
///   2. `SchemaSetup.reset!`'s truncate list → the app's own models
///   3. `FixtureLoader.load_all!`'s constant scan → explicit calls
fn render_test_helper(
    fixture_lcs: &[LibraryClass],
    truncate_lines: &[String],
    helper_ivars: &[String],
    cruby: bool,
) -> String {
    // (1) The require chain. The source list is a hand-maintained
    // SUBSET that stopped tracking the runtime as it grew: by
    // 2026-08-16 `boot.rb` required 23 files this did not, so a
    // harness-loaded app died at `uninitialized constant ActionText`
    // — a require gap that reads exactly like a modeling gap.
    //
    // Defers to `boot.rb`, which is the app's whole chain in its
    // curated order and NOTHING that starts anything. Not `main.rb`:
    // when this was written the spinel-AOT main.rb booted the server at
    // its top level (the `__FILE__ == $PROGRAM_NAME` guard cannot work
    // under AOT), so a test that required it opened the dev database
    // and died at `sqlite3_open(…) failed (14)` before running an
    // assertion. main.rb now boots only in `Main.start`, which the
    // compile root calls; boot.rb stays the half both share.
    const REQUIRE_BLOCK: &str = "require_relative \"../runtime/base64\"";
    const REQUIRE_BLOCK_END: &str = "require_relative \"../app/models\"";

    // (2) Per-test isolation. `_adapter_truncate` exists only on models
    // with a backing schema table; the caller applies that gate.
    const TRUNCATE_BLOCK: &str = "      Article._adapter_truncate if defined?(Article)
      Comment._adapter_truncate if defined?(Comment)";

    // (3) Fixture loading — spinel's AOT model has no runtime constant
    // table, so the scan is materialized at emit time.
    const SCAN_BLOCK: &str = "    Object.constants.sort.each do |c|
      next unless c.to_s.end_with?(\"Fixtures\")
      mod = Object.const_get(c)
      next unless mod.is_a?(Module)
      next unless mod.respond_to?(:_fixtures_load!)
      mod._fixtures_load!
    end";

    debug_assert!(
        SPINEL_TEST_HELPER.contains(SCAN_BLOCK),
        "runtime/spinel/test/test_helper.rb FixtureLoader.load_all! body \
         changed; update SCAN_BLOCK in render_test_helper"
    );
    debug_assert!(
        SPINEL_TEST_HELPER.contains(TRUNCATE_BLOCK),
        "runtime/spinel/test/test_helper.rb SchemaSetup.reset! truncate \
         list changed; update TRUNCATE_BLOCK in render_test_helper"
    );

    let mut out = SPINEL_TEST_HELPER.to_string();

    // (1) — replace the whole span, comments included, so no stale
    // rationale survives next to the line that replaced it.
    let (Some(start), Some(end)) = (out.find(REQUIRE_BLOCK), out.find(REQUIRE_BLOCK_END)) else {
        debug_assert!(
            false,
            "runtime/spinel/test/test_helper.rb require chain changed; \
             update REQUIRE_BLOCK/_END in render_test_helper"
        );
        return out;
    };
    out.replace_range(
        start..end + REQUIRE_BLOCK_END.len(),
        "# The app's whole boot chain, in its curated order: the runtime,\n\
         # config/schema, config/routes, app/models, app/views. boot.rb\n\
         # starts nothing — main.rb requires it too, then adds the server.\n\
         # One owner for the order; a harness-local copy of the list\n\
         # drifts, and did (23 files short, read as a modeling gap).\n\
         require_relative \"../boot\"\n\
         # The CGI/1.1 request parser. boot.rb does not carry it — the\n\
         # tep server never parses a query string through it — but this\n\
         # harness does (`CgiIo.parse_form_into`, below), so a `?query=`\n\
         # test was the only thing in the tree to reach an undefined\n\
         # constant. Test-only, like the resolver and HTTP stubs beside it.\n\
         require_relative \"../runtime/cgi_io\"\n\
         # Rails' generated config/environments/test.rb:\n\
         # `config.action_controller.allow_forgery_protection = false`.\n\
         # boot.rb loaded the ruby family's forgery check; a test posts\n\
         # without a token, as Rails' own integration tests do.\n\
         ActionController::Base.allow_forgery_protection = false\n\
         # One call for the process. `load_rake_tasks!` returns immediately\n\
         # once the graph exists, so a file-scope `load_tasks` in a test\n\
         # is not copied into the emit.\n\
         Rails.application.load_tasks",
    );

    // (2)
    let truncate = if truncate_lines.is_empty() {
        String::from("      # no table-backed models")
    } else {
        truncate_lines
            .iter()
            .map(|line| format!("      {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    out = out.replace(TRUNCATE_BLOCK, &truncate);

    // (3)
    // `fixture_lcs` ORDER, not sorted. The lowerer topologically sorts
    // the fixtures parent-before-child (`fixture_to_library::
    // load_order`); re-sorting here alphabetically threw that away and
    // is how campfire loaded `users` last, after the five fixtures that
    // reference one. Two owners for one order, and the second had no
    // idea the first had computed anything.
    let names: Vec<&str> = fixture_lcs.iter().map(|lc| lc.name.0.as_str()).collect();
    let explicit = if names.is_empty() {
        // Empty FixtureLoader.load_all! body: no fixtures to load.
        // Keep the indentation consistent so the substitution result
        // is still valid Ruby (a `def`/`end` with no statements).
        String::from("    # no fixtures")
    } else {
        names
            .iter()
            .map(|name| format!("    {name}._fixtures_load!"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut out = out.replace(SCAN_BLOCK, &explicit);
    if cruby {
        out.push_str(
            r#"
# Minitest::Mock's `Object#stub` for CRuby test suites (`require "minitest/mock"`).
# Defined test-only on the CRuby harness (never in production `boot.rb` or Spinel AOT).
unless Object.method_defined?(:stub)
  class Object
    def stub(name, val_or_callable, *block_args, **block_kwargs, &block)
      $__minitest_stub_seq = ($__minitest_stub_seq || 0) + 1
      new_name = :"__minitest_stub__#{name}_#{$__minitest_stub_seq}"
      metaclass = singleton_class
      was_private = metaclass.private_method_defined?(name, false)
      was_protected = metaclass.protected_method_defined?(name, false)
      owns_method = metaclass.method_defined?(name, false) || was_private
      aliased = false
      defined = false
      if owns_method
        metaclass.send(:alias_method, new_name, name)
        aliased = true
      end
      metaclass.send(:define_method, name) do |*args, **kwargs, &blk|
        if val_or_callable.respond_to?(:call)
          if kwargs.empty?
            val_or_callable.call(*args, &blk)
          else
            val_or_callable.call(*args, **kwargs, &blk)
          end
        else
          if blk
            if block_kwargs.empty?
              blk.call(*block_args)
            else
              blk.call(*block_args, **block_kwargs)
            end
          end
          val_or_callable
        end
      end
      defined = true
      yield self
    ensure
      if defined && metaclass && (metaclass.method_defined?(name, false) || metaclass.private_method_defined?(name, false))
        metaclass.send(:remove_method, name)
      end
      if aliased
        metaclass.send(:alias_method, name, new_name)
        metaclass.send(:private, name) if was_private
        metaclass.send(:protected, name) if was_protected
        metaclass.send(:remove_method, new_name)
      end
    end
  end
end
"#,
        );
        if !names.is_empty() {
            out.push_str("\nclass TestBase\n");
            for name in &names {
                let stem = fixture_file_stem(name);
                writeln!(
                    out,
                    "  unless method_defined?(:{stem})\n\
                     \x20   def {stem}(*names)\n\
                     \x20     return {name}.public_send(names[0]) if names.length == 1\n\
                     \x20     names.map {{ |n| {name}.public_send(n) }}\n\
                     \x20   end\n\
                     \x20 end"
                )
                .unwrap();
            }
            out.push_str("end\n");
        }
        if !helper_ivars.is_empty() {
            out.push_str("\nif defined?(ActionView::TestCase)\n  ActionView::TestCase.instance_variable_set(:@__rh_helper_ivars, {\n");
            for name in helper_ivars {
                writeln!(out, "    {name:?}.to_sym => true,").unwrap();
            }
            out.push_str("  }.freeze)\nend\n");
        }
    }
    out
}

/// `ArticleTest` → `article`, `ArticlesControllerTest` →
/// `articles_controller` (strip Test suffix, snake_case). Used for the
/// `test/<dir>/<stem>_test.rb` output path.
/// File stem for a test program, with the namespace FLATTENED into the
/// name: `Rooms::ClosedsControllerTest` → `rooms_closeds_controller`.
///
/// `snake_case` alone passes `::` straight through — the same trap
/// 147d5848 fixed for model/controller output paths and require anchors,
/// which the test path never got. It produced
/// `test/rooms::closeds_controller_test.rb`, and a `::` in a filename is
/// not merely ugly: the emitted Makefile globs `*.rbs` into `RBS_SRC`
/// and lists the programs in `SPINEL_TESTS`, and a `::` in a Make
/// prerequisite parses as a second target separator —
/// `Makefile:149: *** multiple target patterns.  Stop.` campfire emits
/// 33 such tests, so `make build` failed before spinel saw a line of it.
///
/// Flattened with `_` rather than nested with `underscore()`'s `/`,
/// because the spin relocation moves an in-lane test to `test/<basename>`
/// (`apply_spinel_test_layout`): a nested path would collapse to its last
/// segment there, so `Rooms::ClosedsControllerTest` and
/// `Accounts::ClosedsControllerTest` would both land on
/// `closeds_controller_test.rb` and one would overwrite the other.
fn test_file_stem(class_name: &str) -> String {
    let stem = class_name.strip_suffix("Test").unwrap_or(class_name);
    crate::naming::underscore(stem).replace('/', "_")
}

/// The `test/<dir>/` a lowered test class is written under — the
/// Rails layout, read back off the class: its parent says what kind
/// of test it is, and the `ControllerTest` suffix is the one
/// convention that predates the parent check. Everything else is a
/// model test, which is where a plain `ActiveSupport::TestCase` lives
/// in Rails too — campfire's `test/lib/` files are that, and land
/// under `models/` here rather than growing a fourth dir the Makefile
/// and the suite runner would each have to learn.
fn test_subdir(lc: &LibraryClass) -> &'static str {
    let parent = lc.parent.as_ref().map(|p| p.0.as_str()).unwrap_or("");
    if lc.name.0.as_str().ends_with("ControllerTest") {
        "controllers"
    } else if parent.ends_with("Channel::TestCase") || parent.ends_with("Connection::TestCase") {
        "channels"
    } else if parent == "ActionView::TestCase" {
        "helpers"
    } else {
        "models"
    }
}


#[cfg(test)]
mod method_sig_tests {
    use super::*;
    use crate::dialect::{AccessorKind, Param};
    use crate::effect::EffectSet;
    use crate::expr::{Expr, ExprNode, Literal};
    use crate::ident::Symbol;
    use crate::span::Span;

    #[test]
    fn unbound_param_binds_follow_the_target_policy() {
        assert!(!crate::build_target::BuildTarget::Ruby.param_binds_enabled(None));
        assert!(crate::build_target::BuildTarget::Spinel.param_binds_enabled(None));
    }

    // `def get_from_cache(opts = {}, &block)` — an optional positional with
    // a default plus a captured block param must both round-trip into the
    // emitted signature (regression: both were dropped → `def f` + arity
    // crash / undefined `block`). See the lobsters runtime-wiring probe.
    #[test]
    fn emit_method_renders_optional_default_and_block_param() {
        let m = MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("get_from_cache"),
            receiver: MethodReceiver::Instance,
            params: vec![Param::with_default(
                Symbol::from("opts"),
                Expr::new(Span::synthetic(), ExprNode::Hash { entries: vec![], kwargs: false }),
            )],
            body: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            signature: None,
            effects: EffectSet::pure(),
            enclosing_class: None,
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: Some(Param::positional(Symbol::from("block"))),
        };
        let out = emit_method(&m);
        assert!(
            out.contains("def get_from_cache(opts = {}, &block)"),
            "got:\n{out}"
        );
    }
}
