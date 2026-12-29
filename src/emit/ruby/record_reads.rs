//! What a page asks of the records it reads, answered without building it again each time.
//!
//! A chain on an association (`room.messages.where(…)`) asks each row `has_attribute?` before it seats the owner on
//! it (`inverse_seating`), which reads the model's lists of columns. The shared model lowering writes a list in the
//! shape every target lowers, an Array built by the method that answers it: on a Ruby VM, two new Arrays per row.
//! A `belongs_to` preload reads each row's key with `record[:creator_id]`, whose `case name.to_s` copies the name.
//! A hydrated row's Dirty baseline is a copy of the Hash `attributes` has just built for it.
//!
//! CRuby and JRuby trees only, last of the model passes: the strict targets and Spinel keep the shared shape.

use crate::det::{HashMap, HashSet};
use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver};
use crate::emit::shared::schema_sql::Dialect;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::Ty;

/// The class-level lists of column names a record's reads consult.
const NAME_LISTS: [&str; 12] = [
    "schema_columns",
    "schema_attribute_api_names",
    "schema_attribute_api_casting_names",
    "schema_boolean_columns",
    "schema_time_columns",
    "schema_date_columns",
    "schema_decimal_columns",
    "schema_coded_columns",
    "schema_enum_columns",
    "schema_uuid_query_columns",
    "schema_json_coder_columns",
    "schema_integer_enum_columns",
];

/// Class-level schema lookup Hashes whose bodies are pure symbol/literal Hash literals.
const SCHEMA_HASH_METHODS: [&str; 3] = [
    "schema_decimal_scales",
    "schema_column_types",
    "schema_integer_query_limits",
];

/// `library`: the app's modules and other classes, which may override what a model answers.
/// `keeps_defaults`: models whose `from_stmt` kept `new` (including `REPLAYED_CLASS_BODY` models).
/// `keeps_defaults_hard`: models with structural blockers (prepends, subclasses, custom `new`, aliases, dynamic default scope).
pub(super) fn apply(
    lcs: &mut [LibraryClass],
    app: &crate::App,
    library: &[LibraryClass],
    keeps_defaults: &HashSet<ClassId>,
    keeps_defaults_hard: &HashSet<ClassId>,
) {
    let builds_its_table = models_building_their_table(lcs, library);
    let lazy_json_models = models_eligible_for_lazy_json_snapshot(lcs, library);
    let direct_hydration = models_eligible_for_direct_hydration(lcs, library, keeps_defaults_hard);
    let lazy_dirty = models_eligible_for_lazy_dirty(lcs, library);
    let custom_instantiate = models_with_custom_instantiate(lcs, library);
    let cow_eligible_ivars = models_eligible_for_cow_lazy_dirty(
        lcs,
        library,
        &direct_hydration,
        &lazy_dirty,
        keeps_defaults,
        &builds_its_table,
        &custom_instantiate,
    );
    let hydrate_all_models: HashSet<ClassId> = lcs
        .iter()
        .filter(|lc| {
            lc.methods().any(|m| {
                m.receiver == MethodReceiver::Class
                    && m.name.as_str() == "_hydrate_all"
                    && m.name_span.is_synthetic()
            })
        })
        .map(|lc| lc.name.clone())
        .collect();
    let col_bits_by_class = collect_model_column_bits(lcs);
    for lc in lcs.iter_mut() {
        let keeps_the_row = builds_its_table.contains(&lc.name);
        let needs_runtime_guard = keeps_defaults.contains(&lc.name);
        let cow_ivars = cow_eligible_ivars.get(&lc.name);
        let direct_plan = if direct_hydration.contains(&lc.name) {
            build_direct_hydration_plan(
                lc,
                keeps_the_row,
                lazy_dirty.contains(&lc.name),
                cow_ivars.is_some(),
                !custom_instantiate.contains(&lc.name),
                needs_runtime_guard,
            )
        } else {
            None
        };
        let mut synthesize_snapshot: Option<MethodDef> = None;
        for method in lc.methods_mut() {
            freeze_name_list(method);
            freeze_schema_hash(method);
            compare_a_symbol_by_its_name(method);
            rewrite_single_alias_readers(method);
            compare_a_symbol_by_its_name_in_decode_plucked(method);
            rewrite_loaded_predicate(method);
            if keeps_the_row && method.receiver == MethodReceiver::Class && matches!(method.name.as_str(), "from_row" | "from_stmt") {
                keep_the_row_attributes_built(&mut method.body);
            }
            if method.receiver == MethodReceiver::Instance
                && method.name.as_str() == "_attributes_snapshot"
                && method.name_span.is_synthetic()
            {
                rewrite_json_loads_to_raw_baselines(&mut method.body);
            }
        }
        if lazy_json_models.contains(&lc.name)
            && !lc.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "_attributes_snapshot")
            && let Some(attrs) = lc.methods().find(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "attributes")
        {
            synthesize_snapshot = build_lazy_json_snapshot(attrs);
        }
        if let Some(snap) = synthesize_snapshot {
            lc.add_method(snap);
        }
        if let Some(plan) = direct_plan {
            install_direct_hydration(lc, plan);
        }
        install_cruby_preload_tree(lc);
        install_decode_plucked_metadata(lc);
        mass_attribute_writer_as_case(lc);
        dedup_update_methods(lc);
        if let Some(ivars) = cow_ivars {
            instrument_cow_lazy_dirty_writers(lc, ivars);
        }
        // Narrow unloaded-column guards, short-circuit nil temporal readers,
        // synthesize raw DB time ISO8601/JSON helpers, and route folded
        // multi-row `Db.prepare` + `while Db.step?` + `Model.from_stmt`
        // loops through `Model._hydrate_all(sql)` (using bulk `Db._fetch_rows`).
        let empty_bits: HashMap<Symbol, u64> = HashMap::default();
        let col_bits = col_bits_by_class.get(&lc.name).unwrap_or(&empty_bits);
        let mut dt_cols_for_model: Vec<Symbol> = Vec::new();
        for method in lc.methods_mut() {
            inline_unloaded_column_guard(&mut method.body, col_bits);
            if method.receiver == MethodReceiver::Instance
                && method.name_span.is_synthetic()
                && method.params.is_empty()
                && short_circuit_nil_temporal_reader(&mut method.body)
            {
                dt_cols_for_model.push(method.name.clone());
            } else {
                short_circuit_nil_temporal_reader(&mut method.body);
            }
            if !(method.receiver == MethodReceiver::Class
                && matches!(method.name.as_str(), "_hydrate_all" | "_hydrate_all_fallback"))
            {
                rewrite_folded_multi_hydrate(&mut method.body, &hydrate_all_models);
            }
        }
        install_raw_db_time_helpers(lc, &dt_cols_for_model, col_bits);
        install_cruby_peer_batch_preloading(lc, app);
        optimize_lazy_empty_has_many_preloads(lc);
    }
    let model_dt_cols = super::cruby_peepholes::collect_model_datetime_columns(app);
    super::cruby_peepholes::apply(lcs, app, &model_dt_cols, true);
}

/// The models whose `attributes` is, for every row they hydrate, a new Hash that nothing else holds and that has no
/// Array in it: the snapshot `_note_hydrated` takes of it would be an equal Hash. A subclass's row comes from the
/// same factory, so an override there counts against its ancestors, and one in a module against every model. A
/// snapshot a class overrides is its descendants' too, whose own `attributes` does not replace it.
fn models_building_their_table(lcs: &[LibraryClass], library: &[LibraryClass]) -> HashSet<ClassId> {
    let is_table = |m: &MethodDef| m.receiver == MethodReceiver::Instance && m.name.as_str() == "attributes" && is_scalar_table(&m.body);
    let mut models: HashSet<ClassId> = lcs.iter().filter(|lc| lc.methods().any(is_table)).map(|lc| lc.name.clone()).collect();
    let all = || lcs.iter().chain(library);
    let is_snapshot = |m: &MethodDef| {
        m.receiver == MethodReceiver::Instance && matches!(m.name.as_str(), "_attributes_snapshot" | "_typed_store_stored")
    };
    let parent_of = |id: &ClassId| all().find(|c| c.name == *id && c.parent.is_some()).and_then(|c| c.parent.clone());
    models.retain(|model| {
        let mut above = parent_of(model);
        for _ in 0..32 {
            let Some(id) = above else { break };
            if all().any(|c| c.name == id && c.methods().any(is_snapshot)) {
                return false;
            }
            above = parent_of(&id);
        }
        true
    });
    for lc in all() {
        let overrides = |m: &MethodDef| {
            m.receiver == MethodReceiver::Instance
                && match m.name.as_str() {
                    "attributes" => !is_scalar_table(&m.body),
                    "_attributes_snapshot" | "_typed_store_stored" => true,
                    _ => false,
                }
        };
        if !lc.methods().any(overrides) && !lc.calls().any(names_attributes) {
            continue;
        }
        if lc.is_module {
            return HashSet::default();
        }
        let mut at = Some(lc.name.clone());
        for _ in 0..32 {
            let Some(id) = at else { break };
            models.remove(&id);
            at = parent_of(&id);
        }
    }
    models
}

/// Whether a call the class body runs names `attributes`, as one that defines it does: `define_method(:attributes)`,
/// `alias_method :attributes, :seen`, `class_eval "def attributes …"`.
fn names_attributes(call: &Expr) -> bool {
    let mut named = match &*call.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str() == "attributes",
        ExprNode::Lit { value: Literal::Str { value } } => value.contains("attributes"),
        _ => false,
    };
    call.node.for_each_child(&mut |child| named |= names_attributes(child));
    named
}

/// `{ "id" => @id, "title" => @title }`, every value of a type that is no Array, or an enum's label
/// (`ActiveRecord.enum_label(…)`, a String or nil whose type the constants' lowering drops).
fn is_scalar_value(value: &Expr) -> bool {
    fn is_scalar(ty: &Ty) -> bool {
        match ty {
            Ty::Union { variants } => variants.iter().all(is_scalar),
            ty => ty.is_scalar() || matches!(ty, Ty::Time | Ty::Nil),
        }
    }
    let is_label = matches!(&*value.node, ExprNode::Send { recv: Some(recv), method, .. }
        if matches!(method.as_str(), "enum_label" | "enum_label_str")
            && matches!(&*recv.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveRecord"));
    value.ty.as_ref().is_some_and(is_scalar) || is_label
}

fn is_scalar_table(body: &Expr) -> bool {
    let ExprNode::Hash { entries, kwargs: false } = &*body.node else { return false };
    entries.iter().all(|(_, value)| is_scalar_value(value))
}

fn json_baseline_method(e: &Expr) -> Option<&'static str> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else {
        return None;
    };
    let ExprNode::Const { path } = &*recv.node else { return None };
    if path.len() != 1 || path[0].as_str() != "RoundhouseJsonColumn" {
        return None;
    }
    match (method.as_str(), args.len()) {
        ("load", 1) => Some("raw_baseline"),
        ("load_store", 1) => Some("raw_store_baseline"),
        ("load_hstore", 1) => Some("raw_hstore_baseline"),
        ("load_coded", 2) => Some("raw_coded_baseline"),
        _ => None,
    }
}

fn is_encryption_decrypt_call(e: &Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    let ExprNode::Const { path } = &*recv.node else { return false };
    path.iter().map(|s| s.as_str()).eq(["ActiveRecord", "Encryption"])
        && method.as_str() == "decrypt_column"
        && args.len() == 3
}

fn extract_encryption_decrypt_args(e: &Expr) -> Option<[Expr; 3]> {
    if is_encryption_decrypt_call(e)
        && let ExprNode::Send { args, .. } = &*e.node
    {
        return Some([args[0].clone(), args[1].clone(), args[2].clone()]);
    }
    if let ExprNode::BeginRescue { body, rescues, else_branch: None, ensure: None, .. } = &*e.node
        && rescues.len() == 1
        && is_encryption_decrypt_call(body)
        && rescues[0].classes.len() == 1
        && matches!(
            &*rescues[0].classes[0].node,
            ExprNode::Const { path }
                if path.iter().map(|s| s.as_str()).eq(["ActiveRecord", "Encryption", "Errors", "Base"])
        )
        && let ExprNode::Send { args, .. } = &*body.node
    {
        return Some([args[0].clone(), args[1].clone(), args[2].clone()]);
    }
    None
}

fn has_json_load_call(e: &Expr) -> bool {
    if json_baseline_method(e).is_some() || extract_encryption_decrypt_args(e).is_some() {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |child| found |= has_json_load_call(child));
    found
}

fn rewrite_json_loads_to_raw_baselines(e: &mut Expr) -> bool {
    if let Some(replacement) = json_baseline_method(e) {
        // Check for JSON load wrapping an encrypted column decrypt call.
        let nested_enc = if let ExprNode::Send { method, args, .. } = &*e.node {
            match (method.as_str(), args.as_slice()) {
                ("load", [inner]) => extract_encryption_decrypt_args(inner).map(|a| (a, "load", None)),
                ("load_store", [inner]) => extract_encryption_decrypt_args(inner).map(|a| (a, "load_store", None)),
                ("load_coded", [coder, inner]) => extract_encryption_decrypt_args(inner).map(|a| (a, "load_coded", Some(coder.clone()))),
                _ => None,
            }
        } else {
            None
        };
        if let Some(([raw, det, support_unencrypted], json_mode, coder)) = nested_enc {
            let span = e.span;
            let recv = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("RoundhouseJsonColumn")] });
            let mut new_args = vec![
                raw,
                det,
                support_unencrypted,
                Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(json_mode) } }),
            ];
            if let Some(c) = coder {
                new_args.push(c);
            }
            *e = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(recv),
                    method: Symbol::from("raw_encrypted_json_baseline"),
                    args: new_args,
                    block: None,
                    parenthesized: true,
                },
            );
            return true;
        }
        if let ExprNode::Send { method, .. } = &mut *e.node {
            *method = Symbol::from(replacement);
        }
        return true;
    }
    if let Some([raw, det, support_unencrypted]) = extract_encryption_decrypt_args(e) {
        let span = e.span;
        let recv = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("RoundhouseJsonColumn")] });
        *e = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(recv),
                method: Symbol::from("raw_encrypted_baseline"),
                args: vec![raw, det, support_unencrypted],
                block: None,
                parenthesized: true,
            },
        );
        return true;
    }
    let mut changed = false;
    e.node.for_each_child_mut(&mut |child| changed |= rewrite_json_loads_to_raw_baselines(child));
    changed
}

fn models_eligible_for_lazy_json_snapshot(lcs: &[LibraryClass], library: &[LibraryClass]) -> HashSet<ClassId> {
    let is_synth_json_attrs = |m: &MethodDef| {
        m.receiver == MethodReceiver::Instance
            && m.name.as_str() == "attributes"
            && m.name_span.is_synthetic()
            && has_json_load_call(&m.body)
    };
    let mut models: HashSet<ClassId> = lcs
        .iter()
        .filter(|lc| lc.methods().any(is_synth_json_attrs))
        .map(|lc| lc.name.clone())
        .collect();
    if models.is_empty() {
        return models;
    }
    let all = || lcs.iter().chain(library);
    let parent_of = |id: &ClassId| all().find(|c| c.name == *id && c.parent.is_some()).and_then(|c| c.parent.clone());
    let blocks_snapshot = |m: &MethodDef| {
        m.receiver == MethodReceiver::Instance
            && match m.name.as_str() {
                "attributes" => !m.name_span.is_synthetic(),
                "_attributes_snapshot" => !m.name_span.is_synthetic(),
                _ => false,
            }
    };
    for lc in all() {
        if !lc.methods().any(blocks_snapshot) && !lc.calls().any(names_attributes) {
            continue;
        }
        if lc.is_module {
            return HashSet::default();
        }
        let mut at = Some(lc.name.clone());
        for _ in 0..32 {
            let Some(id) = at else { break };
            models.remove(&id);
            at = parent_of(&id);
        }
    }
    models
}

fn wrap_snap_value(val: Expr) -> Expr {
    let span = val.span;
    let recv = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("RoundhouseJsonColumn")] });
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from("snap_value"),
            args: vec![val],
            block: None,
            parenthesized: true,
        },
    )
}

fn build_lazy_json_snapshot(attrs: &MethodDef) -> Option<MethodDef> {
    let mut body = attrs.body.clone();
    let hash_expr = match &mut *body.node {
        ExprNode::Hash { .. } => &mut body,
        ExprNode::Seq { exprs } => exprs.last_mut()?,
        _ => return None,
    };
    let ExprNode::Hash { entries, kwargs: false } = &mut *hash_expr.node else {
        return None;
    };
    let mut rewrote_any = false;
    for (_, val) in entries.iter_mut() {
        if rewrite_json_loads_to_raw_baselines(val) {
            rewrote_any = true;
        } else if !is_scalar_value(val) {
            let orig = std::mem::replace(val, Expr::new(val.span, ExprNode::Lit { value: Literal::Nil }));
            *val = wrap_snap_value(orig);
        }
    }
    if !rewrote_any {
        return None;
    }
    let mut snap = attrs.clone();
    snap.name = Symbol::from("_attributes_snapshot");
    snap.body = where_attributes_is_as_written(body);
    Some(snap)
}

/// `instance._note_hydrated` -> `instance._note_hydrated_as_built`.
fn keep_the_row_attributes_built(e: &mut Expr) {
    if let ExprNode::Send { recv: Some(_), method, args, block: None, .. } = &mut *e.node
        && method.as_str() == "_note_hydrated"
        && args.is_empty()
    {
        *method = Symbol::from("_note_hydrated_as_built");
        return;
    }
    e.node.for_each_child_mut(&mut keep_the_row_attributes_built);
}

/// `if self.class._attributes_as_written? then <body> else super end`: what `body` answers in place of `attributes`
/// holds only while `attributes` is the method the compiler read.
fn where_attributes_is_as_written(body: Expr) -> Expr {
    let span = body.span;
    let ask = |recv: Expr, method: &str| {
        let method = Symbol::from(method);
        Expr::new(span, ExprNode::Send { recv: Some(recv), method, args: vec![], block: None, parenthesized: false })
    };
    let cond = ask(ask(Expr::new(span, ExprNode::SelfRef), "class"), "_attributes_as_written?");
    let copy = Expr::new(span, ExprNode::Super { args: None, block: None });
    Expr::new(span, ExprNode::If { cond, then_branch: body, else_branch: copy })
}

pub(super) fn marks_direct_hydration_baseline(method: &MethodDef) -> bool {
    method.receiver == MethodReceiver::Class
        && method.name.as_str() == "_rh_direct_hydration_writers"
        && method.name_span.is_synthetic()
}

/// Whether `method` is the `attributes` that a row of `lc` takes its baseline from: the class marks it where it writes
/// it, and Ruby is asked at the class's first row whether `attributes` is that method still. A macro, a hook or a
/// gem may have written another since, which no pass sees.
pub(super) fn marks_as_written(lc: &LibraryClass, method: &MethodDef) -> bool {
    fn asks(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "_note_hydrated_as_built" | "_attributes_as_written?"));
        e.node.for_each_child(&mut |child| found |= asks(child));
        found
    }
    method.receiver == MethodReceiver::Instance && method.name.as_str() == "attributes" && lc.methods().any(|m| asks(&m.body))
}

pub(super) fn marks_decode_plucked_as_written(lc: &LibraryClass, method: &MethodDef) -> bool {
    method.receiver == MethodReceiver::Class
        && method.name.as_str() == "decode_plucked"
        && method.name_span.is_synthetic()
        && lc.methods().any(|m| {
            m.receiver == MethodReceiver::Class
                && m.name.as_str() == "_rh_decode_plucked_cols"
                && m.name_span.is_synthetic()
        })
}

/// `[:id, :title]` -> `[:id, :title].freeze`: a literal of names frozen where it is written is one Array on CRuby,
/// made when the method is compiled. Only a body that is nothing but a list of names, so a method that computes
/// its answer keeps computing it.
fn freeze_name_list(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Class || !NAME_LISTS.contains(&method.name.as_str()) {
        return;
    }
    let ExprNode::Array { elements, .. } = &*method.body.node else { return };
    if !elements.iter().all(|e| matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { .. } })) {
        return;
    }
    let list = method.body.clone();
    let freeze = Symbol::from("freeze");
    let frozen = ExprNode::Send { recv: Some(list.clone()), method: freeze, args: vec![], block: None, parenthesized: false };
    method.body = Expr { node: Box::new(frozen), ..list };
}

/// `{ id: :integer, ... }` -> `{ id: :integer, ... }.freeze`: a literal Hash of
/// scalar/symbol schema metadata frozen where written is allocated once on CRuby
/// instead of rebuilding on every `where`/`pluck`/`type_for_attribute` call.
fn freeze_schema_hash(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Class || !SCHEMA_HASH_METHODS.contains(&method.name.as_str()) {
        return;
    }
    let ExprNode::Hash { entries, kwargs: false } = &*method.body.node else { return };
    let is_const_lit = |e: &Expr| {
        matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Int { .. } | Literal::Str { .. } | Literal::Bool { .. } | Literal::Nil })
    };
    if !entries.iter().all(|(k, v)| is_const_lit(k) && is_const_lit(v)) {
        return;
    }
    let hash = method.body.clone();
    let freeze = Symbol::from("freeze");
    let frozen = ExprNode::Send { recv: Some(hash.clone()), method: freeze, args: vec![], block: None, parenthesized: false };
    method.body = Expr { node: Box::new(frozen), ..hash };
}

fn extract_decode_plucked_cols(expr: &Expr, col_param: &str, val_param: &str, out: &mut Vec<String>) -> bool {
    match &*expr.node {
        ExprNode::Var { name, .. } if name.as_str() == val_param => true,
        ExprNode::If { cond, else_branch, .. } => {
            let ExprNode::Send { recv: Some(lhs), method, args, block: None, .. } = &*cond.node else {
                return false;
            };
            if method.as_str() != "==" || args.len() != 1 {
                return false;
            }
            let ExprNode::Send { recv: Some(col_var), method: to_s, args: to_s_args, block: None, .. } = &*lhs.node else {
                return false;
            };
            if to_s.as_str() != "to_s"
                || !to_s_args.is_empty()
                || !matches!(&*col_var.node, ExprNode::Var { name, .. } if name.as_str() == col_param)
            {
                return false;
            }
            let ExprNode::Lit { value: Literal::Str { value: col_name } } = &*args[0].node else {
                return false;
            };
            out.push(col_name.clone());
            extract_decode_plucked_cols(else_branch, col_param, val_param, out)
        }
        _ => false,
    }
}

/// Emit `self._rh_decode_plucked_cols` for models with a pure synthetic
/// `self.decode_plucked(column, value)` so `Relation#pluck` and `#pluck_sql`
/// can prove in O(1) that non-JSON/non-array columns need no `decode_plucked`
/// dispatch while still honoring any subclass or runtime override via
/// `_rh_decode_plucked_as_written`.
fn install_decode_plucked_metadata(lc: &mut LibraryClass) {
    if lc.is_module
        || lc.methods().any(|m| {
            m.receiver == MethodReceiver::Class
                && (m.name.as_str() == "_rh_decode_plucked_cols"
                    || (m.name.as_str() == "decode_plucked" && !m.name_span.is_synthetic()))
        })
    {
        return;
    }
    let Some(dp) = lc.methods().find(|m| {
        m.receiver == MethodReceiver::Class
            && m.name.as_str() == "decode_plucked"
            && m.name_span.is_synthetic()
    }) else {
        return;
    };
    if dp.params.len() != 2 {
        return;
    }
    let col_param = dp.params[0].name.as_str();
    let val_param = dp.params[1].name.as_str();
    let root = match &*dp.body.node {
        ExprNode::Seq { exprs } if exprs.len() == 2 => &exprs[1],
        _ => &dp.body,
    };
    let mut cols = Vec::new();
    if !extract_decode_plucked_cols(root, col_param, val_param, &mut cols) || cols.is_empty() {
        return;
    }
    let mut src = String::from("def self._rh_decode_plucked_cols\n  @_rh_decode_plucked_cols ||= {\n");
    for col in cols {
        let q = super::expr::ruby_str_literal(&col);
        src.push_str(&format!("    {q} => true,\n    :{q} => true,\n"));
    }
    src.push_str("  }.freeze\nend\n");
    let mut cls_methods = crate::runtime_src::parse_methods(&src)
        .expect("record_reads: _rh_decode_plucked_cols parses");
    for m in &mut cls_methods {
        m.receiver = MethodReceiver::Class;
        m.name_span = Span::synthetic();
        m.enclosing_class = Some(lc.name.0.clone());
    }
    lc.add_methods(cls_methods);
}

/// `name = name.name if name.is_a?(::Symbol)` before the `case name.to_s` of a model's `[]`: `Symbol#name` is the
/// Symbol's own frozen String, where `to_s` copies it, and `to_s` of a String is that String. Only where nothing
/// else in the method reads the name, as an app's own `[]` may.
fn compare_a_symbol_by_its_name(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Instance || method.name.as_str() != "[]" {
        return;
    }
    let [param] = method.params.as_slice() else { return };
    let name = param.name.as_str();
    let ExprNode::Case { scrutinee, .. } = &*method.body.node else { return };
    let ExprNode::Send { recv: Some(recv), method: called, args, block: None, .. } = &*scrutinee.node else { return };
    let compares_name = matches!(&*recv.node, ExprNode::Var { name: read, .. } if read.as_str() == name)
        && called.as_str() == "to_s"
        && args.is_empty();
    if !compares_name || uses(&method.body, name) != 1 {
        return;
    }
    let take_name = format!("def key({name})\n  {name} = {name}.name if {name}.is_a?(::Symbol)\nend\n");
    let mut parsed = crate::runtime_src::parse_methods(&take_name).expect("record_reads: generated source parses");
    let case = method.body.clone();
    method.body = Expr::new(case.span, ExprNode::Seq { exprs: vec![parsed.remove(0).body, case] });
}

/// Whether `e` is `@__selected_aliases[<name>.to_s]`, the synthesized fallback lookup in `synth_index_read`.
/// Passing `name.name` (frozen) there reads the same Hash key without exposing or mutating the key.
fn is_selected_alias_lookup(e: &Expr, name: &str) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if method.as_str() != "[]"
        || !matches!(&*recv.node, ExprNode::Ivar { name: iv } if iv.as_str() == "__selected_aliases")
    {
        return false;
    }
    matches!(
        args.as_slice(),
        [arg] if matches!(
            &*arg.node,
            ExprNode::Send { recv: Some(r), method: m, args: a, block: None, .. }
            if m.as_str() == "to_s" && a.is_empty() && matches!(&*r.node, ExprNode::Var { name: v, .. } if v.as_str() == name)
        )
    )
}

/// How many times `e` reads the parameter `name`, or passes it on through a bare `super`.
fn uses(e: &Expr, name: &str) -> usize {
    if is_selected_alias_lookup(e, name) {
        return 0;
    }
    let mut count = match &*e.node {
        ExprNode::Var { name: read, .. } => usize::from(read.as_str() == name),
        ExprNode::Super { .. } => 1,
        _ => 0,
    };
    e.node.for_each_child(&mut |child| count += uses(child, name));
    count
}

/// `column = column.name if column.is_a?(::Symbol)` at the top of synthetic `decode_plucked(column, value)`:
/// `Symbol#name` returns the Symbol's frozen String without allocating per plucked row.
fn compare_a_symbol_by_its_name_in_decode_plucked(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Class
        || method.name.as_str() != "decode_plucked"
        || !method.name_span.is_synthetic()
    {
        return;
    }
    let Some(param) = method.params.first() else { return };
    if param.name.as_str() != "column" {
        return;
    }
    let src = "def key(column)\n  column = column.name if column.is_a?(::Symbol)\nend\n";
    let mut parsed = crate::runtime_src::parse_methods(src).expect("record_reads: decode_plucked guard parses");
    let body = method.body.clone();
    method.body = Expr::new(body.span, ExprNode::Seq { exprs: vec![parsed.remove(0).body, body] });
}

/// Synthetic `<assoc>_loaded?` whose body is a bare `@<assoc>_loaded` ivar read becomes `@<assoc>_loaded == true`,
/// so an `allocate`-hydrated record whose association flags start unset still returns strict `false`.
fn rewrite_loaded_predicate(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Instance
        || !method.name_span.is_synthetic()
        || !method.params.is_empty()
        || !method.name.as_str().ends_with("_loaded?")
    {
        return;
    }
    let ExprNode::Ivar { name } = &*method.body.node else { return };
    let span = method.body.span;
    let ivar = Expr::new(span, ExprNode::Ivar { name: name.clone() });
    let lit_true = Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } });
    method.body = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ivar),
            method: Symbol::from("=="),
            args: vec![lit_true],
            block: None,
            parenthesized: false,
        },
    );
}

#[derive(Clone, Copy)]
enum ReadKind {
    Int,
    IntOpt,
    Float,
    FloatOpt,
    DecimalOpt(Option<i64>),
    Bool,
    BoolOpt,
    Text,
    TextOpt,
    Binary,
    BinaryOpt,
}

impl ReadKind {
    fn from_db_method(name: &str) -> Option<Self> {
        match name {
            "column_int" => Some(Self::Int),
            "column_int_opt" => Some(Self::IntOpt),
            "column_float" => Some(Self::Float),
            "column_float_opt" => Some(Self::FloatOpt),
            "column_decimal_opt" => Some(Self::DecimalOpt(None)),
            "column_bool" => Some(Self::Bool),
            "column_bool_opt" => Some(Self::BoolOpt),
            "column_text" => Some(Self::Text),
            "column_text_opt" => Some(Self::TextOpt),
            "column_binary" => Some(Self::Binary),
            "column_binary_opt" => Some(Self::BinaryOpt),
            _ => None,
        }
    }

    fn spec_sym(self) -> &'static str {
        match self {
            Self::Int => ":int",
            Self::IntOpt => ":int_opt",
            Self::Float => ":float",
            Self::FloatOpt => ":float_opt",
            Self::DecimalOpt(_) => ":decimal_opt",
            Self::Bool => ":bool",
            Self::BoolOpt => ":bool_opt",
            Self::Text => ":text",
            Self::TextOpt => ":text_opt",
            Self::Binary => ":binary",
            Self::BinaryOpt => ":binary_opt",
        }
    }

    fn inline_decode_expr(self, var: &str) -> String {
        match self {
            Self::Int => format!("{var}.is_a?(::Integer) ? {var} : ::Db._row_int({var})"),
            Self::IntOpt => format!("{var}.nil? || {var}.is_a?(::Integer) ? {var} : ::Db._row_int_opt({var})"),
            Self::Float => format!("{var}.is_a?(::Float) ? {var} : ::Db._row_float({var})"),
            Self::FloatOpt => format!("{var}.nil? || {var}.is_a?(::Float) ? {var} : ::Db._row_float_opt({var})"),
            Self::DecimalOpt(None) => format!("::Db._row_decimal_opt({var})"),
            Self::DecimalOpt(Some(scale)) => format!("::Db._row_decimal_opt({var}, {scale})"),
            Self::Bool => format!("{var} == 1 ? true : ({var} == 0 ? false : ::Db._row_bool({var}))"),
            Self::BoolOpt => format!("{var}.nil? ? nil : ({var} == 1 ? true : ({var} == 0 ? false : ::Db._row_bool_opt({var})))"),
            Self::Text => format!("{var}.is_a?(::String) && {var}.encoding != ::Encoding::BINARY ? {var} : ::Db._row_text({var})"),
            Self::TextOpt => format!("{var}.nil? ? nil : ({var}.is_a?(::String) && {var}.encoding != ::Encoding::BINARY ? {var} : ::Db._row_text_opt({var}))"),
            Self::Binary => format!("::Db._row_binary({var})"),
            Self::BinaryOpt => format!("{var}.nil? ? nil : ::Db._row_binary_opt({var})"),
        }
    }
}

enum ColumnWrite {
    DirectIvar(Symbol),
    ArrayRaw(Symbol),
    SetterCall(Symbol),
}

struct ParsedColumn {
    idx: usize,
    read_kind: ReadKind,
    write: ColumnWrite,
}

struct DirectHydrationPlan {
    columns: Vec<ParsedColumn>,
    has_after_initialize: bool,
    keeps_the_row: bool,
    lazy_dirty: bool,
    cow_lazy_dirty: bool,
    needs_runtime_guard: bool,
    bypassed_writers: Vec<Symbol>,
    specs: Option<Vec<(Symbol, &'static str, String)>>,
}

fn unknown_call_mentions(call: &Expr, target: &str) -> bool {
    let mut found = match &*call.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str() == target,
        ExprNode::Lit { value: Literal::Str { value } } => value.contains(target),
        _ => false,
    };
    call.node.for_each_child(&mut |child| found |= unknown_call_mentions(child, target));
    found
}

fn const_path_to_class_id(e: &Expr) -> Option<ClassId> {
    let ExprNode::Const { path } = &*e.node else { return None };
    if path.is_empty() {
        return None;
    }
    let joined: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
    Some(ClassId(Symbol::from(joined.join("::"))))
}

fn collect_prepend_targets(lc: &LibraryClass, out: &mut Vec<Option<ClassId>>) {
    for call in lc.calls() {
        if let ExprNode::Send { recv: None, method, args, .. } = &*call.node
            && method.as_str() == "prepend"
        {
            for arg in args {
                out.push(const_path_to_class_id(arg));
            }
        }
    }
}

fn build_class_index<'a>(lcs: &'a [LibraryClass], library: &'a [LibraryClass]) -> HashMap<ClassId, Vec<&'a LibraryClass>> {
    let mut by_name: HashMap<ClassId, Vec<&'a LibraryClass>> = HashMap::default();
    for lc in lcs.iter().chain(library) {
        by_name.entry(lc.name.clone()).or_default().push(lc);
    }
    by_name
}

fn parent_of_in<'a>(by_name: &HashMap<ClassId, Vec<&'a LibraryClass>>, id: &ClassId) -> Option<ClassId> {
    by_name.get(id)?.iter().find_map(|c| c.parent.clone())
}

/// Collects every module transitively included or prepended by `start` and its ancestors.
/// Returns `None` if an unresolvable `prepend` target is encountered.
fn collect_reachable_modules<'a>(
    start: &ClassId,
    by_name: &HashMap<ClassId, Vec<&'a LibraryClass>>,
) -> Option<Vec<&'a LibraryClass>> {
    let mut visited: HashSet<ClassId> = HashSet::default();
    let mut stack: Vec<ClassId> = Vec::new();
    let mut cur = Some(start.clone());
    for _ in 0..32 {
        let Some(id) = cur else { break };
        if let Some(defs) = by_name.get(&id) {
            for def in defs {
                for inc in def.includes() {
                    if visited.insert(inc.clone()) {
                        stack.push(inc.clone());
                    }
                }
                let mut prepends = Vec::new();
                collect_prepend_targets(def, &mut prepends);
                for target in prepends {
                    let target = target?;
                    if !by_name.contains_key(&target) {
                        return None;
                    }
                    if visited.insert(target.clone()) {
                        stack.push(target);
                    }
                }
            }
        }
        cur = parent_of_in(by_name, &id);
    }
    let mut out = Vec::new();
    let mut steps = 0;
    while let Some(mod_id) = stack.pop() {
        steps += 1;
        if steps > 128 {
            return None;
        }
        if let Some(defs) = by_name.get(&mod_id) {
            for def in defs {
                out.push(*def);
                for inc in def.includes() {
                    if visited.insert(inc.clone()) {
                        stack.push(inc.clone());
                    }
                }
                let mut prepends = Vec::new();
                collect_prepend_targets(def, &mut prepends);
                for target in prepends {
                    let target = target?;
                    if !by_name.contains_key(&target) {
                        return None;
                    }
                    if visited.insert(target.clone()) {
                        stack.push(target);
                    }
                }
            }
        }
    }
    Some(out)
}

fn models_eligible_for_direct_hydration(
    lcs: &[LibraryClass],
    library: &[LibraryClass],
    keeps_defaults: &HashSet<ClassId>,
) -> HashSet<ClassId> {
    let by_name = build_class_index(lcs, library);
    let mut eligible = HashSet::default();
    let has_any_init = |c: &LibraryClass| {
        c.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "initialize")
            || c.calls().any(|u| unknown_call_mentions(u, "initialize"))
    };
    for lc in lcs {
        if lc.is_module || keeps_defaults.contains(&lc.name) {
            continue;
        }
        let has_synth_init = lc.methods().any(|m| {
            m.receiver == MethodReceiver::Instance && m.name.as_str() == "initialize" && m.name_span.is_synthetic()
        });
        let has_custom_init = lc.methods().any(|m| {
            m.receiver == MethodReceiver::Instance && m.name.as_str() == "initialize" && !m.name_span.is_synthetic()
        }) || lc.calls().any(|u| unknown_call_mentions(u, "initialize"));
        if !has_synth_init || has_custom_init {
            continue;
        }
        let mut blocked = false;
        let mut above = parent_of_in(&by_name, &lc.name);
        for _ in 0..32 {
            let Some(id) = above else { break };
            if let Some(defs) = by_name.get(&id)
                && defs.iter().any(|c| has_any_init(c))
            {
                blocked = true;
                break;
            }
            above = parent_of_in(&by_name, &id);
        }
        if blocked {
            continue;
        }
        let Some(mods) = collect_reachable_modules(&lc.name, &by_name) else {
            continue;
        };
        if mods.iter().any(|m| has_any_init(m)) {
            continue;
        }
        eligible.insert(lc.name.clone());
    }
    eligible
}

pub(super) fn models_with_custom_instantiate(lcs: &[LibraryClass], library: &[LibraryClass]) -> HashSet<ClassId> {
    let by_name = build_class_index(lcs, library);
    let mut custom = HashSet::default();
    let has_custom = |c: &LibraryClass| {
        c.methods().any(|m| {
            m.receiver == MethodReceiver::Class && m.name.as_str() == "instantiate" && !m.name_span.is_synthetic()
        }) || c.calls().any(|u| unknown_call_mentions(u, "instantiate"))
    };
    for lc in lcs {
        let has_synth = lc.methods().any(|m| {
            m.receiver == MethodReceiver::Class && m.name.as_str() == "instantiate" && m.name_span.is_synthetic()
        });
        if !has_synth || has_custom(lc) {
            custom.insert(lc.name.clone());
            continue;
        }
        let mut blocked = false;
        let mut above = parent_of_in(&by_name, &lc.name);
        for _ in 0..32 {
            let Some(id) = above else { break };
            if let Some(defs) = by_name.get(&id)
                && defs.iter().any(|c| has_custom(c))
            {
                blocked = true;
                break;
            }
            above = parent_of_in(&by_name, &id);
        }
        if blocked {
            custom.insert(lc.name.clone());
            continue;
        }
        let Some(mods) = collect_reachable_modules(&lc.name, &by_name) else {
            custom.insert(lc.name.clone());
            continue;
        };
        if mods.iter().any(|m| has_custom(m)) {
            custom.insert(lc.name.clone());
        }
    }
    custom
}

fn models_eligible_for_lazy_dirty(lcs: &[LibraryClass], library: &[LibraryClass]) -> HashSet<ClassId> {
    let by_name = build_class_index(lcs, library);
    let mut models: HashSet<ClassId> = lcs
        .iter()
        .filter(|lc| {
            !lc.is_module
                && lc.methods().any(|m| {
                    m.receiver == MethodReceiver::Instance
                        && m.name.as_str() == "attributes"
                        && m.name_span.is_synthetic()
                })
        })
        .map(|lc| lc.name.clone())
        .collect();
    if models.is_empty() {
        return models;
    }
    let blocks_lazy = |c: &LibraryClass| {
        c.methods().any(|m| match m.receiver {
            MethodReceiver::Instance => match m.name.as_str() {
                "_typed_store_stored" => true,
                "attributes" | "_attributes_snapshot" => !m.name_span.is_synthetic(),
                _ => false,
            },
            // A callable virtual-attribute default (`def self.__default_<attr>`)
            // can yield record-specific values; reconstructing another instance
            // for the Dirty baseline would re-evaluate it. Constant literal
            // defaults remain safe.
            MethodReceiver::Class => {
                m.name.as_str().starts_with("__default_")
                    && !matches!(&*m.body.node, ExprNode::Lit { .. })
            }
        }) || c.calls().any(|u| {
            unknown_call_mentions(u, "attributes")
                || unknown_call_mentions(u, "_attributes_snapshot")
                || unknown_call_mentions(u, "_typed_store_stored")
        })
    };
    // Remove any model whose own class, ancestor, or reachable module blocks lazy dirty.
    models.retain(|model| {
        let mut cur = Some(model.clone());
        for _ in 0..32 {
            let Some(id) = cur else { break };
            if let Some(defs) = by_name.get(&id)
                && defs.iter().any(|c| blocks_lazy(c))
            {
                return false;
            }
            cur = parent_of_in(&by_name, &id);
        }
        let Some(mods) = collect_reachable_modules(model, &by_name) else {
            return false;
        };
        !mods.iter().any(|m| blocks_lazy(m))
    });
    // Also remove ancestors of any subclass that overrides attributes/_attributes_snapshot/_typed_store_stored.
    for lc in lcs.iter().chain(library) {
        if lc.is_module || !blocks_lazy(lc) {
            continue;
        }
        let mut at = Some(lc.name.clone());
        for _ in 0..32 {
            let Some(id) = at else { break };
            models.remove(&id);
            at = parent_of_in(&by_name, &id);
        }
    }
    models
}

fn is_hydrate_attrs_const(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Const { path }
            if path.iter().map(|s| s.as_str()).eq(["ActiveRecord", "Base", "HYDRATE_ATTRS"])
    )
}

fn const_path_matches_class(path: &[Symbol], id: &ClassId) -> bool {
    let joined: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
    joined.join("::") == id.0.as_str()
}

fn is_note_loaded_guard(e: &Expr) -> bool {
    let ExprNode::If { cond, then_branch, else_branch } = &*e.node else {
        return false;
    };
    matches!(&*cond.node, ExprNode::Ivar { name } if name.as_str() == "__unloaded_columns")
        && matches!(&*else_branch.node, ExprNode::Lit { value: Literal::Nil })
        && matches!(
            &*then_branch.node,
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if method.as_str() == "_note_loaded" && args.len() == 1
        )
}

fn is_fresh_instance_noop_ivar_reset(e: &Expr) -> bool {
    let ExprNode::Assign { target: LValue::Ivar { name }, value } = &*e.node else {
        return false;
    };
    let n = name.as_str();
    match &*value.node {
        ExprNode::Lit { value: Literal::Nil } => {
            n.starts_with("__t_")
                || n.ends_with("_before_type_cast")
                || n.ends_with("_cache")
                || n.ends_with("_held")
                || n.starts_with("__enc_key_")
                || n.starts_with("__enc_plain_")
        }
        ExprNode::Lit { value: Literal::Bool { value: false } } => n.ends_with("_loaded"),
        _ => false,
    }
}

fn unwrap_keep_target_unless_key_changes<'a>(slice: &[&'a Expr]) -> Option<&'a Expr> {
    let [remember, guard] = slice else { return None };
    let ExprNode::Assign { target: LValue::Var { name: was, .. }, .. } = &*remember.node else {
        return None;
    };
    if !(was.as_str().starts_with("__rh_") && was.as_str().ends_with("_was")) {
        return None;
    }
    let ExprNode::BeginRescue { body, rescues, else_branch: None, ensure: Some(ensure_expr), .. } = &*guard.node else {
        return None;
    };
    if !rescues.is_empty() {
        return None;
    }
    let ExprNode::Assign { target: LValue::Ivar { name: loaded }, .. } = &*ensure_expr.node else {
        return None;
    };
    if !loaded.as_str().ends_with("_loaded") {
        return None;
    }
    Some(body)
}

fn is_identity_cast_of_param(e: &Expr, param: &Symbol, read_kind: ReadKind) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    let is_as = matches!(
        &*recv.node,
        ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveSupport"
    );
    let to_scale = method.as_str() == "cast_decimal_to_scale";
    if !is_as || args.len() != if to_scale || method.as_str() == "cast_decimal_column" { 2 } else { 1 } {
        return false;
    }
    if !matches!(&*args[0].node, ExprNode::Var { name, .. } if name == param) {
        return false;
    }
    match (read_kind, method.as_str()) {
        (ReadKind::Int | ReadKind::IntOpt, "cast_integer" | "cast_bigint") => true,
        (ReadKind::Float | ReadKind::FloatOpt, "cast_float" | "cast_decimal" | "cast_decimal_to_scale") => true,
        (ReadKind::DecimalOpt(_) | ReadKind::Int | ReadKind::IntOpt, "cast_decimal_column") => true,
        (ReadKind::Bool | ReadKind::BoolOpt, "cast_boolean") => true,
        (ReadKind::Text | ReadKind::TextOpt, "cast_string") => true,
        _ => false,
    }
}

fn is_param_or_identity_cast(e: &Expr, param: &Symbol, read_kind: ReadKind) -> bool {
    matches!(&*e.node, ExprNode::Var { name, .. } if name == param)
        || is_identity_cast_of_param(e, param, read_kind)
}

fn is_normalize_call_of_param(e: &Expr, param: &Symbol, owner: &ClassId, read_kind: ReadKind) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if !method.as_str().starts_with("_normalize_") || args.len() != 1 {
        return false;
    }
    if !is_param_or_identity_cast(&args[0], param, read_kind) {
        return false;
    }
    match &*recv.node {
        ExprNode::Const { path } => const_path_matches_class(path, owner),
        ExprNode::Send { recv: Some(r), method: m, args: a, block: None, .. } => {
            matches!(&*r.node, ExprNode::SelfRef) && m.as_str() == "class" && a.is_empty()
        }
        _ => false,
    }
}

fn is_array_column_load_of_param(e: &Expr, param: &Symbol) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    let is_array_col = matches!(&*recv.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ArrayColumn");
    is_array_col
        && matches!(method.as_str(), "load_ints" | "load_strings")
        && args.len() == 1
        && matches!(&*args[0].node, ExprNode::Var { name, .. } if name == param)
}

fn flatten_seq<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let ExprNode::Seq { exprs } = &*e.node {
        for sub in exprs {
            flatten_seq(sub, out);
        }
    } else {
        out.push(e);
    }
}

fn classify_hydration_setter(lc: &LibraryClass, setter: &Symbol, read_kind: ReadKind) -> Option<ColumnWrite> {
    let mut matches = lc
        .methods()
        .filter(|m| m.receiver == MethodReceiver::Instance && m.name == *setter);
    let m = matches.next()?;
    if matches.next().is_some() || !m.name_span.is_synthetic() {
        return None;
    }
    let [param] = m.params.as_slice() else { return None };
    let mut cur: &Expr = &m.body;
    let mut stmts = Vec::new();
    let final_stmt = loop {
        stmts.clear();
        flatten_seq(cur, &mut stmts);
        let mut slice = stmts.as_slice();
        while let Some((first, rest)) = slice.split_first() {
            if is_note_loaded_guard(first) || is_fresh_instance_noop_ivar_reset(first) {
                slice = rest;
            } else {
                break;
            }
        }
        while let Some((last, rest)) = slice.split_last() {
            if matches!(&*last.node, ExprNode::Lit { value: Literal::Nil })
                || is_fresh_instance_noop_ivar_reset(last)
            {
                slice = rest;
            } else {
                break;
            }
        }
        if let Some(inner) = unwrap_keep_target_unless_key_changes(slice) {
            cur = inner;
            continue;
        }
        break if let [only] = slice { Some(*only) } else { None };
    };
    if let Some(only) = final_stmt
        && let ExprNode::Assign { target: LValue::Ivar { name: ivar }, value } = &*only.node
    {
        if is_param_or_identity_cast(value, &param.name, read_kind)
            || is_normalize_call_of_param(value, &param.name, &lc.name, read_kind)
        {
            return Some(ColumnWrite::DirectIvar(ivar.clone()));
        }
        if setter.as_str().ends_with("_array_raw") && is_array_column_load_of_param(value, &param.name) {
            return Some(ColumnWrite::ArrayRaw(setter.clone()));
        }
    }
    Some(ColumnWrite::SetterCall(setter.clone()))
}

fn extract_schema_columns(lc: &LibraryClass) -> Option<Vec<Symbol>> {
    let m = lc.methods().find(|m| {
        m.receiver == MethodReceiver::Class
            && m.name.as_str() == "schema_columns"
            && m.name_span.is_synthetic()
            && m.params.is_empty()
    })?;
    let arr = match &*m.body.node {
        ExprNode::Array { elements, .. } => elements,
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "freeze" && args.is_empty() =>
        {
            let ExprNode::Array { elements, .. } = &*recv.node else { return None };
            elements
        }
        _ => return None,
    };
    let mut cols = Vec::with_capacity(arr.len());
    for elem in arr {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*elem.node else { return None };
        cols.push(value.clone());
    }
    Some(cols)
}

fn collect_read_ivars(expr: &Expr, out: &mut HashSet<Symbol>) {
    if let ExprNode::Ivar { name } = &*expr.node {
        let s = name.as_str();
        if !s.starts_with("__") {
            out.insert(name.clone());
        }
    }
    expr.node.for_each_child(&mut |child| collect_read_ivars(child, out));
}

fn collect_lvalue_written_ivars(target: &LValue, out: &mut HashSet<Symbol>) {
    match target {
        LValue::Ivar { name } => {
            if !name.as_str().starts_with("__") {
                out.insert(name.clone());
            }
        }
        LValue::Attr { recv, .. } => collect_written_ivars(recv, out),
        LValue::Index { recv, index } => {
            collect_written_ivars(recv, out);
            collect_written_ivars(index, out);
        }
        LValue::Var { .. } | LValue::Const { .. } => {}
    }
}

fn collect_written_ivars(expr: &Expr, out: &mut HashSet<Symbol>) {
    match &*expr.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            collect_lvalue_written_ivars(target, out);
        }
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                collect_lvalue_written_ivars(t, out);
            }
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| collect_written_ivars(child, out));
}

fn collect_self_zero_arg_calls(expr: &Expr, out: &mut HashSet<Symbol>) {
    if let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node
        && args.is_empty()
        && (recv.is_none() || matches!(recv.as_ref().map(|r| &*r.node), Some(ExprNode::SelfRef)))
    {
        out.insert(method.clone());
    }
    expr.node.for_each_child(&mut |child| collect_self_zero_arg_calls(child, out));
}

fn lvalue_writes_any_ivar(target: &LValue, ivars: &HashSet<Symbol>) -> bool {
    match target {
        LValue::Ivar { name } => ivars.contains(name),
        LValue::Attr { recv, .. } => expr_writes_any_ivar(recv, ivars),
        LValue::Index { recv, index } => expr_writes_any_ivar(recv, ivars) || expr_writes_any_ivar(index, ivars),
        LValue::Var { .. } | LValue::Const { .. } => false,
    }
}

fn expr_writes_any_ivar(expr: &Expr, ivars: &HashSet<Symbol>) -> bool {
    let mut writes = match &*expr.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            lvalue_writes_any_ivar(target, ivars)
        }
        ExprNode::MultiAssign { targets, .. } => {
            targets.iter().any(|t| lvalue_writes_any_ivar(t, ivars))
        }
        _ => false,
    };
    if writes {
        return true;
    }
    expr.node.for_each_child(&mut |child| {
        if !writes {
            writes = expr_writes_any_ivar(child, ivars);
        }
    });
    writes
}

fn ivar_arg_touches_baseline(arg: Option<&Expr>, baseline_ivars: &HashSet<Symbol>) -> bool {
    match arg.map(|a| &*a.node) {
        Some(ExprNode::Lit { value: Literal::Sym { value } }) => {
            let name = value.as_str().strip_prefix('@').unwrap_or(value.as_str());
            name.starts_with("__") || baseline_ivars.contains(&Symbol::from(name))
        }
        Some(ExprNode::Lit { value: Literal::Str { value } }) => {
            let name = value.strip_prefix('@').unwrap_or(value.as_str());
            name.starts_with("__") || baseline_ivars.contains(&Symbol::from(name))
        }
        _ => true,
    }
}

fn expr_calls_dynamic_ivar_write(expr: &Expr, baseline_ivars: &HashSet<Symbol>) -> bool {
    let mut found = match &*expr.node {
        ExprNode::Send { method, args, .. }
            if matches!(method.as_str(), "instance_variable_set" | "remove_instance_variable") =>
        {
            ivar_arg_touches_baseline(args.first(), baseline_ivars)
        }
        ExprNode::Send { method, args, .. }
            if matches!(method.as_str(), "send" | "public_send" | "__send__") =>
        {
            let target_is_dyn_ivar = match args.first().map(|a| &*a.node) {
                Some(ExprNode::Lit { value: Literal::Sym { value } }) => {
                    matches!(value.as_str(), "instance_variable_set" | "remove_instance_variable")
                }
                Some(ExprNode::Lit { value: Literal::Str { value } }) => {
                    matches!(value.as_str(), "instance_variable_set" | "remove_instance_variable")
                }
                _ => false,
            };
            let dynamic_target = !matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { .. }));
            let has_splat = args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. }));
            if (target_is_dyn_ivar || dynamic_target) && has_splat {
                true
            } else {
                (target_is_dyn_ivar || (dynamic_target && args.len() >= 2))
                    && ivar_arg_touches_baseline(args.get(1), baseline_ivars)
            }
        }
        ExprNode::Send { method, args, .. }
            if matches!(method.as_str(), "method" | "public_method" | "instance_method") =>
        {
            match args.first().map(|a| &*a.node) {
                Some(ExprNode::Lit { value: Literal::Sym { value } }) => {
                    matches!(value.as_str(), "instance_variable_set" | "remove_instance_variable")
                }
                Some(ExprNode::Lit { value: Literal::Str { value } }) => {
                    matches!(value.as_str(), "instance_variable_set" | "remove_instance_variable")
                }
                _ => true,
            }
        }
        ExprNode::MethodRef { name, .. } => {
            matches!(name.as_str(), "instance_variable_set" | "remove_instance_variable")
        }
        _ => false,
    };
    if found {
        return true;
    }
    expr.node.for_each_child(&mut |child| {
        if !found {
            found = expr_calls_dynamic_ivar_write(child, baseline_ivars);
        }
    });
    found
}

fn is_ancestor_of(
    by_name: &HashMap<ClassId, Vec<&LibraryClass>>,
    candidate_ancestor: &ClassId,
    class_id: &ClassId,
) -> bool {
    let mut cur = parent_of_in(by_name, class_id);
    for _ in 0..32 {
        let Some(id) = cur else { break };
        if &id == candidate_ancestor {
            return true;
        }
        cur = parent_of_in(by_name, &id);
    }
    false
}

/// Models eligible for copy-on-first-write lazy Dirty (`@__rh_raw_row = true`),
/// avoiding retaining the hydrated SQLite row Array on read-only records.
/// A model qualifies when:
/// - it is eligible for direct hydration and lazy Dirty,
/// - all hydrated columns are `DirectIvar` writes (no `ArrayRaw` mutable Array slots
///   or custom `SetterCall`s), and
/// - no non-synthetic method (nor any ancestor, reachable module, or subclass method)
///   directly writes any baseline column ivar or invokes `instance_variable_set`.
fn models_eligible_for_cow_lazy_dirty(
    lcs: &[LibraryClass],
    library: &[LibraryClass],
    direct_hydration: &HashSet<ClassId>,
    lazy_dirty: &HashSet<ClassId>,
    keeps_defaults: &HashSet<ClassId>,
    builds_its_table: &HashSet<ClassId>,
    custom_instantiate: &HashSet<ClassId>,
) -> HashMap<ClassId, HashSet<Symbol>> {
    let by_name = build_class_index(lcs, library);
    let mut eligible: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
    for lc in lcs {
        if lc.is_module || !direct_hydration.contains(&lc.name) || !lazy_dirty.contains(&lc.name) {
            continue;
        }
        let Some(plan) = build_direct_hydration_plan(
            lc,
            builds_its_table.contains(&lc.name),
            true,
            false,
            !custom_instantiate.contains(&lc.name),
            keeps_defaults.contains(&lc.name),
        ) else {
            continue;
        };
        if !plan.columns.iter().all(|c| matches!(c.write, ColumnWrite::DirectIvar(_))) {
            continue;
        }
        let mut baseline_ivars: HashSet<Symbol> = HashSet::default();
        for col in &plan.columns {
            if let ColumnWrite::DirectIvar(iv) = &col.write {
                baseline_ivars.insert(iv.clone());
            }
        }
        let mut snapshot_readers: HashSet<Symbol> = HashSet::default();
        for m in lc.methods() {
            if m.receiver == MethodReceiver::Instance
                && m.name_span.is_synthetic()
                && matches!(m.name.as_str(), "_attributes_snapshot" | "attributes")
            {
                collect_read_ivars(&m.body, &mut baseline_ivars);
                collect_self_zero_arg_calls(&m.body, &mut snapshot_readers);
            }
        }
        // Include storage ivars of non-column ActiveModel `attribute` declarations
        // referenced by `attributes` / `_attributes_snapshot` (via synthetic readers
        // or synthetic `AccessorKind::AttributeWriter` setters) so their writers
        // receive the `_dirty_baseline` guard and direct writes to them disqualify CoW.
        if !snapshot_readers.is_empty() {
            let mut snapshot_writers: HashSet<Symbol> = HashSet::default();
            for r in &snapshot_readers {
                snapshot_writers.insert(Symbol::from(format!("{}=", r.as_str())));
                if let Some(stripped) = r.as_str().strip_prefix("_stored_") {
                    snapshot_writers.insert(Symbol::from(format!("{stripped}=")));
                }
            }
            let mut chain_cur = Some(lc.name.clone());
            for _ in 0..32 {
                let Some(id) = chain_cur else { break };
                if let Some(defs) = by_name.get(&id) {
                    for def in defs {
                        for m in def.methods() {
                            if m.receiver != MethodReceiver::Instance || !m.name_span.is_synthetic() {
                                continue;
                            }
                            if snapshot_readers.contains(&m.name) {
                                collect_read_ivars(&m.body, &mut baseline_ivars);
                                collect_written_ivars(&m.body, &mut baseline_ivars);
                            } else if m.kind == AccessorKind::AttributeWriter
                                && snapshot_writers.contains(&m.name)
                            {
                                collect_written_ivars(&m.body, &mut baseline_ivars);
                            }
                        }
                    }
                }
                chain_cur = parent_of_in(&by_name, &id);
            }
        }
        if baseline_ivars.is_empty() {
            continue;
        }
        let Some(mods) = collect_reachable_modules(&lc.name, &by_name) else {
            continue;
        };
        let mut related: Vec<&LibraryClass> = Vec::new();
        if let Some(defs) = by_name.get(&lc.name) {
            related.extend(defs.iter().copied());
        } else {
            related.push(lc);
        }
        let mut above = parent_of_in(&by_name, &lc.name);
        for _ in 0..32 {
            let Some(id) = above else { break };
            if let Some(defs) = by_name.get(&id) {
                related.extend(defs.iter().copied());
            }
            above = parent_of_in(&by_name, &id);
        }
        related.extend(mods);
        for other in lcs.iter().chain(library) {
            if !other.is_module && other.name != lc.name && is_ancestor_of(&by_name, &lc.name, &other.name) {
                related.push(other);
            }
        }
        let mut blocked = false;
        for rel in related {
            if rel.calls().any(|u| {
                expr_writes_any_ivar(u, &baseline_ivars)
                    || expr_calls_dynamic_ivar_write(u, &baseline_ivars)
                    || unknown_call_mentions(u, "instance_variable_set")
                    || unknown_call_mentions(u, "remove_instance_variable")
            }) {
                blocked = true;
                break;
            }
            for m in rel.methods() {
                let default_writes = m.params.iter().any(|p| {
                    p.default.as_ref().is_some_and(|d| {
                        expr_writes_any_ivar(d, &baseline_ivars)
                            || expr_calls_dynamic_ivar_write(d, &baseline_ivars)
                    })
                });
                if default_writes {
                    blocked = true;
                    break;
                }
                let own_synthetic_inst = std::ptr::eq(rel, lc)
                    && m.receiver == MethodReceiver::Instance
                    && m.name_span.is_synthetic();
                if own_synthetic_inst {
                    continue;
                }
                if expr_writes_any_ivar(&m.body, &baseline_ivars)
                    || expr_calls_dynamic_ivar_write(&m.body, &baseline_ivars)
                {
                    blocked = true;
                    break;
                }
            }
            if blocked {
                break;
            }
        }
        if !blocked {
            eligible.insert(lc.name.clone(), baseline_ivars);
        }
    }
    eligible
}

fn is_cow_lifecycle_method(name: &str) -> bool {
    matches!(
        name,
        "initialize"
            | "_hydrate_from_row_cols"
            | "_hydrate_from_row"
            | "_note_hydrated"
            | "_note_hydrated_as_built"
            | "_note_reloaded"
            | "_clear_lazy_dirty"
            | "reload"
            | "initialize_dup"
            | "_clear_for_dup"
            | "_detach_for_dup"
            | "_restore_attribute_and_unloaded"
    )
}

fn expr_calls_method(expr: &Expr, target_name: &str) -> bool {
    let mut found = matches!(
        &*expr.node,
        ExprNode::Send { method, .. } if method.as_str() == target_name
    );
    if found {
        return true;
    }
    expr.node.for_each_child(&mut |child| {
        if !found {
            found = expr_calls_method(child, target_name);
        }
    });
    found
}

fn strip_settle_held_columns(expr: &Expr) -> Expr {
    match &*expr.node {
        ExprNode::Seq { exprs } => {
            let filtered: Vec<Expr> = exprs
                .iter()
                .filter(|e| {
                    !matches!(
                        &*e.node,
                        ExprNode::Send { method, args, block: None, .. }
                            if method.as_str() == "_settle_held_columns" && args.is_empty()
                    )
                })
                .map(strip_settle_held_columns)
                .collect();
            if filtered.len() == 1 {
                filtered.into_iter().next().unwrap()
            } else {
                Expr::new(expr.span, ExprNode::Seq { exprs: filtered })
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => Expr::new(
            expr.span,
            ExprNode::If {
                cond: cond.clone(),
                then_branch: strip_settle_held_columns(then_branch),
                else_branch: strip_settle_held_columns(else_branch),
            },
        ),
        ExprNode::Super { .. } => Expr::new(
            expr.span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from("_attributes_snapshot"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        ),
        _ => expr.clone(),
    }
}

/// Prepend `_dirty_baseline if @__rh_raw_row.equal?(true)` to every synthetic
/// instance method on `lc` that writes a baseline column ivar (setters, `[]=`,
/// `belongs_to` writers, `_settle_held_columns`, etc.) or calls `_note_loaded`,
/// so `@__rh_raw_row = true` snapshots original hydrated values before the first
/// mutation. When `_attributes_snapshot` (or `attributes`) settles held JSON
/// columns, also synthesize `_rh_cow_dirty_baseline` without `_settle_held_columns`
/// so in-place JSON mutations are not prematurely folded into the baseline.
fn instrument_cow_lazy_dirty_writers(lc: &mut LibraryClass, baseline_ivars: &HashSet<Symbol>) {
    let guard_src = "def _g\n  _dirty_baseline if @__rh_raw_row.equal?(true)\nend\n";
    let guard = crate::runtime_src::parse_methods(guard_src)
        .expect("record_reads: cow dirty guard parses")
        .remove(0)
        .body;
    for m in lc.methods_mut() {
        if m.receiver != MethodReceiver::Instance
            || !m.name_span.is_synthetic()
            || m.kind == AccessorKind::AttributeReader
            || is_cow_lifecycle_method(m.name.as_str())
        {
            continue;
        }
        if expr_writes_any_ivar(&m.body, baseline_ivars) || expr_calls_method(&m.body, "_note_loaded") {
            let span = m.body.span;
            let orig = std::mem::replace(&mut m.body, Expr::new(span, ExprNode::Lit { value: Literal::Nil }));
            m.body = Expr::new(span, ExprNode::Seq { exprs: vec![guard.clone(), orig] });
        }
    }
    let snap_src = lc
        .methods()
        .find(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "_attributes_snapshot" && m.name_span.is_synthetic())
        .or_else(|| {
            lc.methods()
                .find(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "attributes" && m.name_span.is_synthetic())
        });
    if let Some(snap_m) = snap_src
        && expr_calls_method(&snap_m.body, "_settle_held_columns")
    {
        let mut baseline_m = snap_m.clone();
        baseline_m.name = Symbol::from("_rh_cow_dirty_baseline");
        baseline_m.name_span = Span::synthetic();
        baseline_m.body = strip_settle_held_columns(&snap_m.body);
        lc.add_method(baseline_m);
    }
}

fn build_direct_hydration_plan(
    lc: &LibraryClass,
    keeps_the_row: bool,
    lazy_dirty: bool,
    cow_lazy_dirty: bool,
    allow_specs: bool,
    needs_runtime_guard: bool,
) -> Option<DirectHydrationPlan> {
    const RESERVED: [&str; 8] = [
        "_from_stmt_fallback",
        "_hydrate_from_row_cols",
        "_hydrate_from_row",
        "_rh_hydrate_specs",
        "_rh_lazy_dirty_eligible?",
        "_rh_hydrate_after_initialize?",
        "_rh_direct_hydration_owner",
        "_rh_direct_hydration_writers",
    ];
    if lc.methods().any(|m| RESERVED.contains(&m.name.as_str())) {
        return None;
    }
    let from_stmt = lc.methods().find(|m| {
        m.receiver == MethodReceiver::Class && m.name.as_str() == "from_stmt" && m.name_span.is_synthetic()
    })?;
    let [stmt_param] = from_stmt.params.as_slice() else { return None };
    let ExprNode::Seq { exprs } = &*from_stmt.body.node else { return None };
    if exprs.len() < 4 {
        return None;
    }

    // 1. `instance = <Owner>.new(ActiveRecord::Base::HYDRATE_ATTRS)` or
    // `<Owner>.new` (for models kept on bare `new` solely due to `REPLAYED_CLASS_BODY`).
    // STI and plain-subclass bases were rewritten to `case ...` or `self.new`, so they do not match here.
    let ExprNode::Assign { target: LValue::Var { name: inst_var, .. }, value: ctor } = &*exprs[0].node else {
        return None;
    };
    let ExprNode::Send { recv: Some(ctor_recv), method: ctor_method, args: ctor_args, block: None, .. } = &*ctor.node else {
        return None;
    };
    let valid_ctor_args = (ctor_args.len() == 1 && is_hydrate_attrs_const(&ctor_args[0]))
        || (needs_runtime_guard && ctor_args.is_empty());
    if ctor_method.as_str() != "new"
        || !matches!(&*ctor_recv.node, ExprNode::Const { path } if const_path_matches_class(path, &lc.name))
        || !valid_ctor_args
    {
        return None;
    }

    // 2. Column hydration statements: `instance.<setter>(Db.column_*(stmt, i))`
    let mut columns = Vec::new();
    let mut bypassed_writers = Vec::new();
    let mut pos = 1usize;
    while pos < exprs.len() {
        let ExprNode::Send { recv: Some(recv), method: setter, args, block: None, .. } = &*exprs[pos].node else {
            break;
        };
        if !matches!(&*recv.node, ExprNode::Var { name, .. } if name == inst_var) || args.len() != 1 {
            break;
        }
        let ExprNode::Send { recv: Some(db_recv), method: db_method, args: db_args, block: None, .. } = &*args[0].node else {
            break;
        };
        if !matches!(&*db_recv.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Db")
            || !matches!(db_args.len(), 2 | 3)
        {
            break;
        }
        if !matches!(&*db_args[0].node, ExprNode::Var { name, .. } if name == &stmt_param.name) {
            break;
        }
        let ExprNode::Lit { value: Literal::Int { value: col_idx } } = &*db_args[1].node else {
            break;
        };
        if *col_idx != columns.len() as i64 {
            return None;
        }
        let mut read_kind = ReadKind::from_db_method(db_method.as_str())?;
        if let Some(ExprNode::Lit { value: Literal::Int { value } }) = db_args.get(2).map(|scale| &*scale.node) {
            read_kind = ReadKind::DecimalOpt(Some(*value));
        }
        let write = classify_hydration_setter(lc, setter, read_kind)?;
        if matches!(write, ColumnWrite::DirectIvar(_)) {
            bypassed_writers.push(setter.clone());
        }
        columns.push(ParsedColumn { idx: columns.len(), read_kind, write });
        pos += 1;
    }

    let is_inst_call = |expr: &Expr, method_name: &str| -> bool {
        matches!(
            &*expr.node,
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if matches!(&*r.node, ExprNode::Var { name, .. } if name == inst_var)
                    && method.as_str() == method_name
                    && args.is_empty()
        )
    };

    // 3. `instance.mark_persisted!`
    if pos >= exprs.len() || !is_inst_call(&exprs[pos], "mark_persisted!") {
        return None;
    }
    pos += 1;

    // 4. `instance._note_hydrated`
    if pos >= exprs.len() || !is_inst_call(&exprs[pos], "_note_hydrated") {
        return None;
    }
    pos += 1;

    // 5. Optional `instance.after_initialize`
    let has_after_initialize = if pos < exprs.len() && is_inst_call(&exprs[pos], "after_initialize") {
        pos += 1;
        true
    } else {
        false
    };

    // 6. Final `instance`
    if pos + 1 != exprs.len()
        || !matches!(&*exprs[pos].node, ExprNode::Var { name, .. } if name == inst_var)
    {
        return None;
    }

    let specs = if allow_specs
        && let Some(schema_cols) = extract_schema_columns(lc)
        && schema_cols.len() == columns.len()
        && columns.iter().all(|c| !matches!(c.write, ColumnWrite::SetterCall(_)))
    {
        let mut entries = Vec::with_capacity(columns.len());
        for (col_name, parsed) in schema_cols.into_iter().zip(&columns) {
            let (kind_sym, target_sym) = match &parsed.write {
                ColumnWrite::DirectIvar(ivar) => (parsed.read_kind.spec_sym(), format!(":@{}", ivar.as_str())),
                ColumnWrite::ArrayRaw(setter) => (":array_raw", format!(":{}", setter.as_str())),
                ColumnWrite::SetterCall(_) => unreachable!(),
            };
            entries.push((col_name, kind_sym, target_sym));
        }
        Some(entries)
    } else {
        None
    };

    Some(DirectHydrationPlan {
        columns,
        has_after_initialize,
        keeps_the_row,
        lazy_dirty,
        cow_lazy_dirty: lazy_dirty && cow_lazy_dirty,
        needs_runtime_guard,
        bypassed_writers,
        specs,
    })
}

/// The instance methods that fill a record from the cells of one row.
fn row_readers(lc: &LibraryClass, plan: &DirectHydrationPlan) -> Vec<MethodDef> {
    // 1. Instance method: `_hydrate_from_row_cols(row)`
    let mut cols_src = String::from("def _hydrate_from_row_cols(row)\n  @persisted = true\n  @destroyed = false\n");
    for col in &plan.columns {
        match &col.write {
            ColumnWrite::DirectIvar(ivar) if plan.cow_lazy_dirty => match col.read_kind {
                ReadKind::Text => {
                    cols_src.push_str(&format!(
                        "  __v = row[{}]\n  if __v.is_a?(::String) && __v.encoding != ::Encoding::BINARY\n    @{} = __v\n  else\n    @{} = ::Db._row_text(__v)\n    @__rh_raw_row = row\n  end\n",
                        col.idx,
                        ivar.as_str(),
                        ivar.as_str(),
                    ));
                }
                ReadKind::TextOpt => {
                    cols_src.push_str(&format!(
                        "  __v = row[{}]\n  if __v.nil?\n    @{} = nil\n  elsif __v.is_a?(::String) && __v.encoding != ::Encoding::BINARY\n    @{} = __v\n  else\n    @{} = ::Db._row_text_opt(__v)\n    @__rh_raw_row = row\n  end\n",
                        col.idx,
                        ivar.as_str(),
                        ivar.as_str(),
                        ivar.as_str(),
                    ));
                }
                ReadKind::Binary => {
                    cols_src.push_str(&format!(
                        "  __v = row[{}]\n  @{} = ::Db._row_binary(__v)\n  @__rh_raw_row = row\n",
                        col.idx,
                        ivar.as_str(),
                    ));
                }
                ReadKind::BinaryOpt => {
                    cols_src.push_str(&format!(
                        "  __v = row[{}]\n  if __v.nil?\n    @{} = nil\n  else\n    @{} = ::Db._row_binary_opt(__v)\n    @__rh_raw_row = row\n  end\n",
                        col.idx,
                        ivar.as_str(),
                        ivar.as_str(),
                    ));
                }
                _ => {
                    let decoded = col.read_kind.inline_decode_expr("__v");
                    cols_src.push_str(&format!("  __v = row[{}]\n  @{} = {}\n", col.idx, ivar.as_str(), decoded));
                }
            },
            ColumnWrite::DirectIvar(ivar) => {
                let decoded = col.read_kind.inline_decode_expr("__v");
                cols_src.push_str(&format!("  __v = row[{}]\n  @{} = {}\n", col.idx, ivar.as_str(), decoded));
            }
            ColumnWrite::ArrayRaw(setter) | ColumnWrite::SetterCall(setter) => {
                let decoded = col.read_kind.inline_decode_expr("__v");
                cols_src.push_str(&format!("  __v = row[{}]\n  self.{}({})\n", col.idx, setter.as_str(), decoded));
            }
        }
    }
    cols_src.push_str("  self\nend\n");

    // 2. Instance method: `_hydrate_from_row(row)`
    let mut row_src = String::from("def _hydrate_from_row(row)\n  _hydrate_from_row_cols(row)\n");
    if plan.cow_lazy_dirty {
        row_src.push_str("  @__rh_raw_row = true if @__rh_raw_row.nil?\n");
    } else if plan.lazy_dirty {
        row_src.push_str("  @__rh_raw_row = row\n");
    } else if plan.keeps_the_row {
        row_src.push_str("  _note_hydrated_as_built()\n");
    } else {
        row_src.push_str("  _note_hydrated()\n");
    }
    if plan.has_after_initialize {
        row_src.push_str("  after_initialize\n");
    }
    row_src.push_str("  self\nend\n");

    let mut inst_methods = crate::runtime_src::parse_methods(&format!("{cols_src}{row_src}"))
        .expect("record_reads: direct hydration instance methods parse");
    for m in &mut inst_methods {
        m.receiver = MethodReceiver::Instance;
        m.name_span = Span::synthetic();
        m.enclosing_class = Some(lc.name.0.clone());
    }
    inst_methods
}

fn install_direct_hydration(lc: &mut LibraryClass, plan: DirectHydrationPlan) {
    // Not on PostgreSQL, whose `Db` (runtime/spinel/db_pg.rb) hands out no row and defines no `_row_*` to decode one:
    // `from_stmt` and `_hydrate_all` stay as lowered there. The class still says what it holds, which
    // `Relation#load_records` and the Dirty readers ask on either database.
    let reads_rows = Dialect::current() != Dialect::Postgres;
    let class_name = lc.name.clone();
    let owner_path = class_name.0.as_str();
    let mut cls_src = String::new();
    if reads_rows {
        let Some(orig_from_stmt) = lc.methods_mut().find(|m| {
            m.receiver == MethodReceiver::Class && m.name.as_str() == "from_stmt" && m.name_span.is_synthetic()
        }) else {
            return;
        };
        orig_from_stmt.name = Symbol::from("_from_stmt_fallback");
        let readers = row_readers(lc, &plan);
        lc.add_methods(readers);
        cls_src.push_str(
            "def self.from_stmt(stmt)\n  row = ::Db._current_row(stmt)\n  return _from_stmt_fallback(stmt) if row.nil? || _rh_direct_hydration_blocked?\n  allocate._hydrate_from_row(row)\nend\n",
        );
    }

    // 3. The other class methods: owner/runtime-guard metadata, bulk `_hydrate_all(sql)`, + optional `_rh_hydrate_specs` / flags
    cls_src.push_str(&format!("def self._rh_direct_hydration_owner\n  {owner_path}\nend\n"));
    if reads_rows && let Some(orig_hydrate_all) = lc.methods_mut().find(|m| {
        m.receiver == MethodReceiver::Class
            && m.name.as_str() == "_hydrate_all"
            && m.name_span.is_synthetic()
    }) {
        orig_hydrate_all.name = Symbol::from("_hydrate_all_fallback");
        cls_src.push_str(
            "def self._hydrate_all(sql)\n  return _hydrate_all_fallback(sql) if _rh_direct_hydration_blocked? || !(defined?(::SqliteAdapter) && ::ActiveRecord.adapter == ::SqliteAdapter && ::Db.respond_to?(:_fetch_rows))\n  rows = ::Db._fetch_rows(sql)\n  n = rows.length\n  return [] if n == 0\n  out = ::Array.new(n)\n  i = 0\n  while i < n\n    out[i] = allocate._hydrate_from_row(rows[i])\n    i += 1\n  end\n  if n >= 2 && n <= ::ActiveRecord::Base::RH_BATCH_PEERS_MAX\n    i = 0\n    while i < n\n      out[i]._rh_set_batch_peers(out)\n      i += 1\n    end\n  end\n  out\nend\n",
        );
    }
    if let Some(specs) = plan.specs {
        cls_src.push_str("def self._rh_hydrate_specs\n  @_rh_hydrate_specs ||= {\n");
        for (col_name, kind_sym, target_sym) in specs {
            let quoted = super::expr::ruby_str_literal(col_name.as_str());
            cls_src.push_str(&format!("    {quoted} => [{kind_sym}, {target_sym}].freeze,\n"));
        }
        cls_src.push_str("  }.freeze\nend\n");
        cls_src.push_str(&format!(
            "def self._rh_lazy_dirty_eligible?\n  {}\nend\n",
            if plan.lazy_dirty { "true" } else { "false" }
        ));
        cls_src.push_str(&format!(
            "def self._rh_hydrate_after_initialize?\n  {}\nend\n",
            if plan.has_after_initialize { "true" } else { "false" }
        ));
    }
    if plan.cow_lazy_dirty {
        cls_src.push_str(&format!(
            "def self._rh_cow_lazy_dirty?\n  equal?({owner_path})\nend\n"
        ));
    }
    if plan.needs_runtime_guard {
        cls_src.push_str("def self._rh_direct_hydration_writers\n  [");
        for (idx, w) in plan.bypassed_writers.iter().enumerate() {
            if idx > 0 {
                cls_src.push_str(", ");
            }
            cls_src.push(':');
            cls_src.push_str(&super::expr::ruby_str_literal(w.as_str()));
        }
        cls_src.push_str("].freeze\nend\n");
    }
    let mut cls_methods = crate::runtime_src::parse_methods(&cls_src)
        .expect("record_reads: direct hydration class methods parse");
    for m in &mut cls_methods {
        m.receiver = MethodReceiver::Class;
        m.name_span = Span::synthetic();
        m.enclosing_class = Some(lc.name.0.clone());
    }
    lc.add_methods(cls_methods);
}

fn find_preload_target_const(e: &Expr) -> Option<String> {
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
        && method.as_str() == "preload_associations"
        && let ExprNode::Const { path } = &*recv.node
    {
        return Some(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"));
    }
    let mut found = None;
    e.node.for_each_child(&mut |child| {
        if found.is_none() {
            found = find_preload_target_const(child);
        }
    });
    found
}

fn collect_case_sym_arms(e: &Expr, out: &mut Vec<(Symbol, Option<String>)>) {
    if let ExprNode::Case { arms, .. } = &*e.node {
        for arm in arms {
            let target = find_preload_target_const(&arm.body);
            match &arm.pattern {
                crate::expr::Pattern::Lit { value: Literal::Sym { value } } => {
                    out.push((value.clone(), target));
                }
                crate::expr::Pattern::Expr { expr }
                    if matches!(&*expr.node, ExprNode::Lit { value: Literal::Sym { .. } }) =>
                {
                    if let ExprNode::Lit { value: Literal::Sym { value } } = &*expr.node {
                        out.push((value.clone(), target));
                    }
                }
                _ => {}
            }
        }
        return;
    }
    e.node.for_each_child(&mut |child| collect_case_sym_arms(child, out));
}

/// On CRuby, enable level-wise cross-branch preloader batching for nested/array
/// `preload_associations` specs via `ActiveRecord::PreloaderBatch.run`, while
/// keeping flat symbol preloads on the zero-overhead inline loop.
fn install_cruby_preload_tree(lc: &mut LibraryClass) {
    if lc.is_module
        || lc.methods().any(|m| {
            m.receiver == MethodReceiver::Class
                && matches!(m.name.as_str(), "_rh_preload_targets" | "_rh_preload_bt_groups")
        })
    {
        return;
    }
    let Some(dispatch) = lc.methods().find(|m| {
        m.receiver == MethodReceiver::Class && m.name.as_str() == "_preload_dispatch" && m.name_span.is_synthetic()
    }) else {
        return;
    };
    let mut targets = Vec::new();
    collect_case_sym_arms(&dispatch.body, &mut targets);
    if targets.is_empty() {
        return;
    }

    let mut bt_groups: Vec<(Symbol, usize)> = Vec::new();
    for m in lc.methods() {
        if m.receiver == MethodReceiver::Class
            && m.name_span.is_synthetic()
            && let Some(suffix) = m.name.as_str().strip_prefix("_preload_batch_bt_group_")
            && let Ok(idx) = suffix.parse::<usize>()
        {
            let mut arms = Vec::new();
            collect_case_sym_arms(&m.body, &mut arms);
            let mut seen = HashSet::default();
            for (sym, _) in arms {
                if seen.insert(sym.clone()) {
                    bt_groups.push((sym, idx));
                }
            }
        }
    }

    let class_name = lc.name.clone();
    let Some(preload_assoc) = lc.methods_mut().find(|m| {
        m.receiver == MethodReceiver::Class
            && m.name.as_str() == "preload_associations"
            && m.name_span.is_synthetic()
            && m.params.len() == 3
    }) else {
        return;
    };

    let owner_const = format!("::{}", class_name.0.as_str());
    let guard_src = format!(
        "def self._g(records, specs, query)\n  return nil if records.length == 0\n  return ActiveRecord::PreloaderBatch.run(self, records, specs, query) if equal?({owner_const}) && specs.any? {{ |s| s.is_a?(Hash) || s.is_a?(Array) }}\nend\n"
    );
    let mut parsed_guard = crate::runtime_src::parse_methods(&guard_src)
        .expect("record_reads: preload_associations tree guard parses");
    let guard_expr = parsed_guard.remove(0).body;
    let orig_body = preload_assoc.body.clone();
    preload_assoc.body = Expr::new(orig_body.span, ExprNode::Seq { exprs: vec![guard_expr, orig_body] });

    let mut meta_src = String::from("def self._rh_preload_targets\n  @_rh_preload_targets ||= {\n");
    for (sym, target_opt) in targets {
        let key = super::expr::ruby_str_literal(sym.as_str());
        let val = target_opt.as_deref().unwrap_or("nil");
        meta_src.push_str(&format!("    :{key} => {val},\n"));
    }
    meta_src.push_str("  }.freeze\nend\n");
    if !bt_groups.is_empty() {
        meta_src.push_str("def self._rh_preload_bt_groups\n  @_rh_preload_bt_groups ||= {\n");
        for (sym, idx) in bt_groups {
            let key = super::expr::ruby_str_literal(sym.as_str());
            meta_src.push_str(&format!("    :{key} => {idx},\n"));
        }
        meta_src.push_str("  }.freeze\nend\n");
    }
    let mut meta_methods = crate::runtime_src::parse_methods(&meta_src)
        .expect("record_reads: preload metadata methods parse");
    for m in &mut meta_methods {
        m.receiver = MethodReceiver::Class;
        m.name_span = Span::synthetic();
        m.enclosing_class = Some(lc.name.0.clone());
    }
    lc.add_methods(meta_methods);
}

fn is_undeclared_attr_call(expr: &Expr, name_param: &Symbol) -> bool {
    matches!(
        &*expr.node,
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if matches!(&*recv.node, ExprNode::SelfRef)
                && method.as_str() == "_assign_undeclared_attribute"
                && args.len() == 2
                && matches!(&*args[0].node, ExprNode::Var { name, .. } if name == name_param)
    )
}

/// `_assign_mass_attribute`'s chain of `name == "column"` as a `case` on `name`.
// Not the chain, nor a Hash of our own: CRuby jumps to the arm of a `case` whose `when`s are all String literals.
fn mass_attribute_writer_as_case(lc: &mut LibraryClass) {
    if lc.is_module {
        return;
    }
    let Some(writer) = lc.methods_mut().find(|m| {
        m.receiver == MethodReceiver::Instance
            && m.name.as_str() == "_assign_mass_attribute"
            && m.name_span.is_synthetic()
            && m.params.len() == 2
    }) else {
        return;
    };
    let name = writer.params[0].name.clone();
    let ExprNode::Seq { exprs } = &mut *writer.body.node else { return };
    let Some(chain) = exprs.first_mut() else { return };
    let mut arms: Vec<crate::expr::Arm> = Vec::new();
    let mut cur = &*chain;
    while let ExprNode::If { cond, then_branch, else_branch } = &*cur.node {
        let ExprNode::Send { recv: Some(lhs), method, args, block: None, .. } = &*cond.node else { return };
        let [arg] = args.as_slice() else { return };
        let ExprNode::Lit { value: field @ Literal::Str { .. } } = &*arg.node else { return };
        if method.as_str() != "==" || !matches!(&*lhs.node, ExprNode::Var { name: n, .. } if *n == name) {
            return;
        }
        arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Lit { value: field.clone() }, guard: None, body: then_branch.clone() });
        cur = else_branch;
    }
    if arms.is_empty() || !is_undeclared_attr_call(cur, &name) {
        return;
    }
    arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Wildcard, guard: None, body: cur.clone() });
    let scrutinee = Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name });
    *chain = Expr::new(chain.span, ExprNode::Case { scrutinee, arms });
}

fn expr_contains_return(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Return { .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= expr_contains_return(c));
    found
}

fn is_self_save_call(e: &Expr, name: &str) -> bool {
    matches!(
        &*e.node,
        ExprNode::Send { recv, method, args, block: None, .. }
            if method.as_str() == name
                && args.is_empty()
                && (recv.is_none() || recv.as_ref().is_some_and(|r| matches!(&*r.node, ExprNode::SelfRef)))
    )
}

/// Factor identical attribute-assignment prefixes shared by synthesized
/// `update(attrs)` and `update!(attrs)` into `_rh_apply_update_attrs(attrs)`,
/// halving generated Ruby code and ISeq memory for every model.
fn dedup_update_methods(lc: &mut LibraryClass) {
    if lc.is_module
        || lc.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "_rh_apply_update_attrs")
    {
        return;
    }
    let Some(upd_idx) = lc.methods().position(|m| {
        m.receiver == MethodReceiver::Instance
            && m.name.as_str() == "update"
            && m.name_span.is_synthetic()
            && m.params.len() == 1
            && m.block_param.is_none()
            && !m.has_anonymous_block
    }) else {
        return;
    };
    let Some(bang_idx) = lc.methods().position(|m| {
        m.receiver == MethodReceiver::Instance
            && m.name.as_str() == "update!"
            && m.name_span.is_synthetic()
            && m.params.len() == 1
            && m.block_param.is_none()
            && !m.has_anonymous_block
    }) else {
        return;
    };
    if lc.method_at(upd_idx).params[0].name != lc.method_at(bang_idx).params[0].name {
        return;
    }
    let param = lc.method_at(upd_idx).params[0].clone();
    let (prefix, save_call, save_bang_call, self_ref_tail) = {
        let ExprNode::Seq { exprs: u_exprs } = &*lc.method_at(upd_idx).body.node else { return };
        let ExprNode::Seq { exprs: b_exprs } = &*lc.method_at(bang_idx).body.node else { return };
        if u_exprs.len() < 4 || b_exprs.len() != u_exprs.len() + 1 {
            return;
        }
        let u_last = &u_exprs[u_exprs.len() - 1];
        let b_save = &b_exprs[b_exprs.len() - 2];
        let b_self = &b_exprs[b_exprs.len() - 1];
        if !is_self_save_call(u_last, "save")
            || !is_self_save_call(b_save, "save!")
            || !matches!(&*b_self.node, ExprNode::SelfRef)
        {
            return;
        }
        let u_prefix = &u_exprs[..u_exprs.len() - 1];
        let b_prefix = &b_exprs[..b_exprs.len() - 2];
        if u_prefix != b_prefix || u_prefix.iter().any(expr_contains_return) {
            return;
        }
        (u_prefix.to_vec(), u_last.clone(), b_save.clone(), b_self.clone())
    };

    let helper_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: None,
            method: Symbol::from("_rh_apply_update_attrs"),
            args: vec![Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: crate::ident::VarId(0), name: param.name.clone() },
            )],
            block: None,
            parenthesized: true,
        },
    );
    let helper = MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("_rh_apply_update_attrs"),
        receiver: MethodReceiver::Instance,
        params: vec![param],
        body: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: prefix }),
        signature: None,
        effects: Default::default(),
        enclosing_class: Some(lc.name.0.clone()),
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    };
    lc.method_at_mut(upd_idx).body = Expr::new(
        Span::synthetic(),
        ExprNode::Seq { exprs: vec![helper_call.clone(), save_call] },
    );
    lc.method_at_mut(bang_idx).body = Expr::new(
        Span::synthetic(),
        ExprNode::Seq { exprs: vec![helper_call, save_bang_call, self_ref_tail] },
    );
    lc.add_method(helper);
}

/// Map each model's schema columns (including inherited `schema_columns` on STI
/// subclasses) to its 60-bit Fixnum bitmask `1u64 << idx`, matching
/// `ActiveRecord::Base._rh_schema_column_bits` in exact column order.
fn collect_model_column_bits(lcs: &[LibraryClass]) -> HashMap<ClassId, HashMap<Symbol, u64>> {
    let mut own_cols: HashMap<&ClassId, Vec<Symbol>> = HashMap::default();
    let mut parent_of: HashMap<&ClassId, &ClassId> = HashMap::default();
    for lc in lcs {
        if let Some(cols) = extract_schema_columns(lc) {
            own_cols.insert(&lc.name, cols);
        }
        if let Some(p) = &lc.parent {
            parent_of.insert(&lc.name, p);
        }
    }
    let mut out: HashMap<ClassId, HashMap<Symbol, u64>> = HashMap::default();
    for lc in lcs {
        let mut cur = Some(&lc.name);
        let mut cols_opt = None;
        let mut hops = 0usize;
        while let Some(id) = cur && hops < 16 {
            if let Some(cols) = own_cols.get(id) {
                cols_opt = Some(cols);
                break;
            }
            cur = parent_of.get(id).copied();
            hops += 1;
        }
        if let Some(cols) = cols_opt && cols.len() <= 60 {
            let mut map = HashMap::default();
            for (idx, col) in cols.iter().enumerate() {
                map.insert(col.clone(), 1u64 << idx);
            }
            out.insert(lc.name.clone(), map);
        }
    }
    out
}

/// On CRuby, narrow synthesized `if @__unloaded_columns; _missing_attribute(:col); end`
/// (and `_note_loaded(:col)`) guards to Fixnum bitmask checks
/// `if @__unloaded_mask && (@__unloaded_mask & <BIT>) != 0` for models with <= 60
/// schema columns (eliminating Hash#include? / `find_table_entry_ind` on partial
/// `select(...)` rows), falling back to `@__unloaded_columns && @__unloaded_columns.include?(:col)`
/// on wider tables.
fn inline_unloaded_column_guard(expr: &mut Expr, col_bits: &HashMap<Symbol, u64>) {
    let col_sym = if let ExprNode::If { cond, then_branch, else_branch } = &*expr.node
        && matches!(&*cond.node, ExprNode::Ivar { name } if name.as_str() == "__unloaded_columns")
        && matches!(&*else_branch.node, ExprNode::Lit { value: Literal::Nil })
        && let ExprNode::Send { recv: None, method, args, block: None, .. } = &*then_branch.node
        && matches!(method.as_str(), "_missing_attribute" | "_note_loaded")
        && args.len() == 1
        && let ExprNode::Lit { value: Literal::Sym { value } } = &*args[0].node
    {
        Some(value.clone())
    } else {
        None
    };
    if let Some(col) = col_sym {
        let s = Span::synthetic();
        if let ExprNode::If { cond, .. } = expr.node.as_mut() {
            if let Some(&bit) = col_bits.get(&col) {
                let mask_and = Expr::new(
                    s,
                    ExprNode::Send {
                        recv: Some(Expr::new(s, ExprNode::Ivar { name: Symbol::from("__unloaded_mask") })),
                        method: Symbol::from("&"),
                        args: vec![Expr::new(s, ExprNode::Lit { value: Literal::Int { value: bit as i64 } })],
                        block: None,
                        parenthesized: false,
                    },
                );
                let neq_zero = Expr::new(
                    s,
                    ExprNode::Send {
                        recv: Some(mask_and),
                        method: Symbol::from("!="),
                        args: vec![Expr::new(s, ExprNode::Lit { value: Literal::Int { value: 0 } })],
                        block: None,
                        parenthesized: false,
                    },
                );
                *cond = Expr::new(
                    s,
                    ExprNode::BoolOp {
                        op: crate::expr::BoolOpKind::And,
                        surface: crate::expr::BoolOpSurface::Symbol,
                        left: Expr::new(s, ExprNode::Ivar { name: Symbol::from("__unloaded_mask") }),
                        right: neq_zero,
                    },
                );
            } else {
                let check = Expr::new(
                    s,
                    ExprNode::Send {
                        recv: Some(Expr::new(s, ExprNode::Ivar { name: Symbol::from("__unloaded_columns") })),
                        method: Symbol::from("include?"),
                        args: vec![Expr::new(s, ExprNode::Lit { value: Literal::Sym { value: col } })],
                        block: None,
                        parenthesized: true,
                    },
                );
                *cond = Expr::new(
                    s,
                    ExprNode::BoolOp {
                        op: crate::expr::BoolOpKind::And,
                        surface: crate::expr::BoolOpSurface::Symbol,
                        left: Expr::new(s, ExprNode::Ivar { name: Symbol::from("__unloaded_columns") }),
                        right: check,
                    },
                );
            }
        }
        return;
    }
    expr.node.for_each_child_mut(&mut |c| inline_unloaded_column_guard(c, col_bits));
}

/// On CRuby, short-circuit `ActiveSupport.present_db(@__t_<col> ||= ActiveSupport.parse_db_time(@<col>_raw))`
/// when `@<col>_raw.nil?`, avoiding both `parse_db_time(nil)` and `present_db(nil)` on NULL timestamps
/// while preserving any preceding `_missing_attribute` guard. Returns true when rewritten.
fn short_circuit_nil_temporal_reader(expr: &mut Expr) -> bool {
    let raw_ivar = if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node
        && method.as_str() == "present_db"
        && args.len() == 1
        && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveSupport")
        && let ExprNode::OpAssign { target: LValue::Ivar { name: memo_iv }, op: crate::expr::OpAssignOp::OrOr, value } = &*args[0].node
        && memo_iv.as_str().starts_with("__t_")
        && let ExprNode::Send { recv: Some(pr), method: pm, args: pargs, block: None, .. } = &*value.node
        && pm.as_str() == "parse_db_time"
        && pargs.len() == 1
        && matches!(&*pr.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveSupport")
        && let ExprNode::Ivar { name: raw_iv } = &*pargs[0].node
    {
        Some(raw_iv.clone())
    } else {
        None
    };
    if let Some(raw_iv) = raw_ivar {
        let s = Span::synthetic();
        let orig = expr.clone();
        let nil_check = Expr::new(
            s,
            ExprNode::Send {
                recv: Some(Expr::new(s, ExprNode::Ivar { name: raw_iv })),
                method: Symbol::from("nil?"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        *expr = Expr::new(
            s,
            ExprNode::If {
                cond: nil_check,
                then_branch: Expr::new(s, ExprNode::Lit { value: Literal::Nil }),
                else_branch: orig,
            },
        );
        return true;
    }
    let mut changed = false;
    expr.node.for_each_child_mut(&mut |c| changed |= short_circuit_nil_temporal_reader(c));
    changed
}

/// On CRuby, upgrade synthesized `[]`, select-alias readers, and `has_attribute?`
/// to check single-alias ivars (`@__rh_alias0_key`, `@__rh_alias0_val`) before
/// falling back to `@__selected_aliases` Hash.
fn rewrite_single_alias_readers(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Instance {
        return;
    }
    // 1. Model#[] wildcard fallback arm.
    if method.name.as_str() == "[]" && method.params.len() == 1 {
        let param_name = method.params[0].name.as_str().to_string();
        let case_expr = match &mut *method.body.node {
            ExprNode::Case { .. } => Some(&mut method.body),
            ExprNode::Seq { exprs } => exprs.last_mut().filter(|e| matches!(&*e.node, ExprNode::Case { .. })),
            _ => None,
        };
        if let Some(case_e) = case_expr
            && let ExprNode::Case { arms, .. } = &mut *case_e.node
            && let Some(last_arm) = arms.last_mut()
            && matches!(last_arm.pattern, crate::expr::Pattern::Wildcard)
            && let ExprNode::If { cond, then_branch, else_branch } = &*last_arm.body.node
            && matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Nil })
            && matches!(
                &*cond.node,
                ExprNode::Send { recv: Some(r), method: m, args, block: None, .. }
                    if m.as_str() == "nil?" && args.is_empty()
                        && matches!(&*r.node, ExprNode::Ivar { name } if name.as_str() == "__selected_aliases")
            )
            && is_selected_alias_lookup(else_branch, &param_name)
        {
            let src = format!(
                "def _a({param_name})\n  __rh_ak = {param_name}.to_s\n  if @__rh_alias0_key == __rh_ak\n    @__rh_alias0_val\n  elsif @__selected_aliases.nil?\n    nil\n  else\n    @__selected_aliases[__rh_ak]\n  end\nend\n"
            );
            let parsed = crate::runtime_src::parse_methods(&src).expect("record_reads: alias0 [] parses");
            last_arm.body = parsed.into_iter().next().unwrap().body;
        }
        return;
    }

    // 2. Synthesized `has_attribute?(name)` from `select_aliases.rs`.
    if method.name.as_str() == "has_attribute?" && method.params.len() == 1 {
        let param_name = method.params[0].name.as_str().to_string();
        if let ExprNode::Seq { exprs } = &*method.body.node
            && exprs.len() == 4
            && matches!(
                &*exprs[1].node,
                ExprNode::Assign { target: LValue::Var { name, .. }, value }
                    if name.as_str() == "selected"
                        && matches!(&*value.node, ExprNode::Ivar { name: iv } if iv.as_str() == "__selected_aliases")
            )
        {
            let src = format!(
                "def has_attribute?({param_name})\n  return true if super\n  __rh_ak = {param_name}.is_a?(::Symbol) ? {param_name}.name : {param_name}.to_s\n  return true if @__rh_alias0_key == __rh_ak\n  selected = @__selected_aliases\n  return false if selected.nil?\n  selected.key?(__rh_ak)\nend\n"
            );
            let parsed = crate::runtime_src::parse_methods(&src).expect("record_reads: alias0 has_attribute? parses");
            method.body = parsed.into_iter().next().unwrap().body;
        }
        return;
    }

    // 3. Synthesized select-alias reader `def <alias>` from `select_aliases.rs`.
    if method.params.is_empty()
        && let ExprNode::Seq { exprs } = &mut *method.body.node
        && exprs.len() == 3
        && matches!(
            &*exprs[0].node,
            ExprNode::Assign { target: LValue::Var { name, .. }, value }
                if name.as_str() == "selected"
                    && matches!(&*value.node, ExprNode::Ivar { name: iv } if iv.as_str() == "__selected_aliases")
        )
    {
        let alias_lit = super::expr::ruby_str_literal(method.name.as_str());
        let src = format!("def _r\n  return @__rh_alias0_val if @__rh_alias0_key == {alias_lit}\nend\n");
        let guard = crate::runtime_src::parse_methods(&src)
            .expect("record_reads: alias0 reader guard parses")
            .remove(0)
            .body;
        exprs.insert(0, guard);
    }
}

/// Synthesize `_rh_iso8601_<col>(digits = 0, utc = false)` and `_rh_json_<col>`
/// on CRuby models for each synthetic datetime column backed by `@<col>_raw`.
fn install_raw_db_time_helpers(
    lc: &mut LibraryClass,
    dt_cols: &[Symbol],
    col_bits: &HashMap<Symbol, u64>,
) {
    if lc.is_module || dt_cols.is_empty() {
        return;
    }
    let mut src = String::new();
    for col in dt_cols {
        let c = col.as_str();
        let iso_name = format!("_rh_iso8601_{c}");
        let json_name = format!("_rh_json_{c}");
        let guard = if let Some(&bit) = col_bits.get(col) {
            format!("_missing_attribute(:{c}) if @__unloaded_mask && (@__unloaded_mask & {bit}) != 0")
        } else {
            format!("_missing_attribute(:{c}) if @__unloaded_columns && @__unloaded_columns.include?(:{c})")
        };
        if !lc.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == iso_name) {
            src.push_str(&format!(
                "def {iso_name}(digits = 0, utc = false)\n  {guard}\n  return nil if @{c}_raw.nil?\n  utc ? ::ActiveSupport._raw_db_time_utc_iso8601(@{c}_raw, digits) : ::ActiveSupport._raw_db_time_to_iso8601(@{c}_raw, digits)\nend\n"
            ));
        }
        if !lc.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == json_name) {
            src.push_str(&format!(
                "def {json_name}\n  {guard}\n  return nil if @{c}_raw.nil?\n  ::ActiveSupport._raw_db_time_to_json(@{c}_raw)\nend\n"
            ));
        }
    }
    if src.is_empty() {
        return;
    }
    let mut helpers = crate::runtime_src::parse_methods(&src)
        .expect("record_reads: raw db time helpers parse");
    for m in &mut helpers {
        m.receiver = MethodReceiver::Instance;
        m.name_span = Span::synthetic();
        m.enclosing_class = Some(lc.name.0.clone());
    }
    for m in helpers {
        lc.add_method(m);
    }
}

/// Enable sibling batch auto-preloading (`@__rh_batch_peers`) and write-gen-safe
/// `has_one` nil caching (`@<name>_nil_wgen`) on CRuby models.
fn install_cruby_peer_batch_preloading(lc: &mut LibraryClass, app: &crate::App) {
    if lc.is_module {
        return;
    }
    let Some(model) = app.models.iter().find(|m| m.name == lc.name) else {
        return;
    };
    let user_methods: HashSet<&str> = model
        .methods()
        .filter(|m| m.receiver == MethodReceiver::Instance)
        .map(|m| m.name.as_str())
        .collect();

    // 1. Add optional `__rh_into = nil` parameter to direct `_preload_batch_<name>(records)`
    //    methods (`BelongsTo`, `HasOne`, `HasMany`, `HasManyScoped`) so peer batch lookups
    //    can populate a per-request map without eagerly setting `@<assoc>_loaded` on untouched peers.
    let mut peer_capable: HashSet<String> = HashSet::default();
    for m in lc.methods_mut() {
        if m.receiver != MethodReceiver::Class || !m.name_span.is_synthetic() || m.params.len() != 1 {
            continue;
        }
        let Some(assoc_name) = m.name.as_str().strip_prefix("_preload_batch_") else { continue };
        if assoc_name.starts_with("bt_group_") {
            continue;
        }
        let ExprNode::Seq { exprs } = &mut *m.body.node else { continue };
        if exprs.len() < 4 {
            continue;
        }
        let Some(last_var) = (match &*exprs[exprs.len() - 1].node {
            ExprNode::Var { name, .. } => Some(name.as_str().to_string()),
            _ => None,
        }) else {
            continue;
        };
        // Second-to-last statement must be `records.each { |r| ... }`.
        let each_idx = exprs.len() - 2;
        let is_records_each = matches!(
            &*exprs[each_idx].node,
            ExprNode::Send { recv: Some(r), method, args, block: Some(_), .. }
                if method.as_str() == "each" && args.is_empty()
                    && matches!(&*r.node, ExprNode::Var { name, .. } if name == &m.params[0].name)
        );
        if !is_records_each {
            continue;
        }
        let has_by_id = exprs[..each_idx].iter().any(|e| {
            matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str() == "by_id")
        });
        let has_grouped = exprs[..each_idx].iter().any(|e| {
            matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str() == "grouped")
        });
        let has_ids = exprs[..each_idx].iter().any(|e| {
            matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str() == "ids")
        });
        if !has_ids || (!has_by_id && !has_grouped) {
            continue;
        }
        let map_var = if has_grouped { "grouped" } else { "by_id" };
        let hook_src = format!(
            "def self._h\n  if !__rh_into.nil?\n    ids.each {{ |__rh_k| __rh_into[__rh_k] = {map_var}[__rh_k] }}\n    return {last_var}\n  end\nend\n"
        );
        let hook_expr = crate::runtime_src::parse_methods(&hook_src)
            .expect("record_reads: peer batch into hook parses")
            .remove(0)
            .body;
        m.params.push(crate::dialect::Param {
            name: Symbol::from("__rh_into"),
            default: Some(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })),
            rest: false,
            keyword: false,
            forwarding: false,
            from_keyword: false,
            from_kwrest: false,
        });
        exprs.insert(each_idx, hook_expr);
        peer_capable.insert(assoc_name.to_string());
    }

    // 2. Instrument synthesized association readers for peer batch lookup + `has_one` nil cache.
    let mut has_one_nil_names: Vec<String> = Vec::new();
    let mut seen_assocs: HashSet<&str> = HashSet::default();
    for assoc in model.associations().collect::<Vec<_>>().into_iter().rev() {
        let name = assoc.name().as_str();
        if !seen_assocs.insert(name) || user_methods.contains(name) {
            continue;
        }
        let has_peer_batch = peer_capable.contains(name);
        match assoc {
            crate::dialect::Association::BelongsTo { foreign_key, polymorphic: false, .. } if has_peer_batch => {
                let fk = foreign_key.as_str();
                if let Some(reader) = lc.methods_mut().find(|m| {
                    m.receiver == MethodReceiver::Instance && m.name.as_str() == name && m.params.is_empty()
                }) && let ExprNode::Seq { exprs } = &mut *reader.body.node
                    && exprs.len() >= 2
                    && matches!(&*exprs[0].node, ExprNode::If { cond, .. } if matches!(&*cond.node, ExprNode::Ivar { name: iv } if iv.as_str() == format!("{name}_loaded")))
                {
                    let src = format!(
                        "def _p\n  if !::Fiber[:__rh_peer_map].nil? && !@{fk}.nil? && @{fk} != 0 && @{fk} != \"\"\n    __rh_pv = self.class._rh_peer_batch_lookup(self, :{name}, @{fk}, :{fk})\n    unless __rh_pv.equal?(::ActiveRecord::Base::RH_PEER_MISS)\n      _preload_{name}(__rh_pv)\n      return @{name}_cache\n    end\n  end\nend\n"
                    );
                    let hook = crate::runtime_src::parse_methods(&src)
                        .expect("record_reads: belongs_to peer hook parses")
                        .remove(0)
                        .body;
                    exprs.insert(1, hook);
                }
            }
            crate::dialect::Association::HasOne { primary_key, through: None, .. } => {
                let ok = primary_key.as_ref().map(|s| s.as_str()).unwrap_or("id");
                if let Some(reader) = lc.methods_mut().find(|m| {
                    m.receiver == MethodReceiver::Instance && m.name.as_str() == name && m.params.is_empty()
                }) && let ExprNode::Seq { exprs } = &mut *reader.body.node
                    && exprs.len() >= 2
                    && matches!(&*exprs[0].node, ExprNode::If { cond, .. } if matches!(&*cond.node, ExprNode::Ivar { name: iv } if iv.as_str() == format!("{name}_loaded")))
                {
                    // Upgrade `if @<name>_cache.nil?; nil; else; @<name>_loaded = true; end`
                    // to stamp `@<name>_nil_wgen = ::Db.write_generation` on nil.
                    let mut upgraded_nil_cache = false;
                    for stmt in exprs.iter_mut() {
                        if let ExprNode::If { cond, then_branch, else_branch } = &mut *stmt.node
                            && matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Nil })
                            && matches!(
                                &*cond.node,
                                ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                                    if method.as_str() == "nil?" && args.is_empty()
                                        && matches!(&*r.node, ExprNode::Ivar { name: iv } if iv.as_str() == format!("{name}_cache"))
                            )
                            && matches!(
                                &*else_branch.node,
                                ExprNode::Assign { target: LValue::Ivar { name: iv }, .. }
                                    if iv.as_str() == format!("{name}_loaded")
                            )
                        {
                            let stamp_src = format!(
                                "def _s\n  if defined?(::Db) && ::Db.respond_to?(:write_generation) && (!::Db.respond_to?(:_current_scopes) || ::Db._current_scopes.nil?) && (!::Db.respond_to?(:active_db_pool) || ::Db.active_db_pool.nil?) && (!::ActiveRecord::Base.respond_to?(:_rh_active_secondary_pool) || ::ActiveRecord::Base._rh_active_secondary_pool.nil?)\n    @{name}_nil_wgen = ::Db.write_generation\n    @{name}_nil_snap = ::Db.respond_to?(:read_snapshot_token) ? ::Db.read_snapshot_token : nil\n    if @{name}_nil_snap\n      @{name}_nil_dv_conn = nil\n      @{name}_nil_dv = nil\n    elsif ::Db.respond_to?(:current_data_version_handle)\n      @{name}_nil_dv_conn = ::Db.current_data_version_handle\n      @{name}_nil_dv = @{name}_nil_dv_conn ? ::Db.current_data_version : nil\n    else\n      @{name}_nil_dv_conn = nil\n      @{name}_nil_dv = ::Db.respond_to?(:current_data_version) ? ::Db.current_data_version : nil\n    end\n  end\nend\n"
                            );
                            *then_branch = crate::runtime_src::parse_methods(&stamp_src)
                                .expect("record_reads: has_one nil wgen stamp parses")
                                .remove(0)
                                .body;
                            upgraded_nil_cache = true;
                            break;
                        }
                    }
                    let mut insert_at = 1usize;
                    if upgraded_nil_cache {
                        let guard_src = format!(
                            "def _g\n  return nil if !@{name}_nil_wgen.nil? && defined?(::Db) && ::Db.respond_to?(:write_generation) && (!::Db.respond_to?(:_current_scopes) || ::Db._current_scopes.nil?) && (!::Db.respond_to?(:active_db_pool) || ::Db.active_db_pool.nil?) && (!::ActiveRecord::Base.respond_to?(:_rh_active_secondary_pool) || ::ActiveRecord::Base._rh_active_secondary_pool.nil?) && @{name}_nil_wgen == ::Db.write_generation && (@{name}_nil_snap ? (::Db.respond_to?(:read_snapshot_token) && ::Db.read_snapshot_token == @{name}_nil_snap) : (::Db.respond_to?(:current_data_version_handle) ? (!@{name}_nil_dv_conn.nil? && ::Db.current_data_version_handle.equal?(@{name}_nil_dv_conn) && @{name}_nil_dv == ::Db.current_data_version) : (!::Db.respond_to?(:current_data_version) || @{name}_nil_dv == ::Db.current_data_version)))\nend\n"
                        );
                        let guard = crate::runtime_src::parse_methods(&guard_src)
                            .expect("record_reads: has_one nil wgen guard parses")
                            .remove(0)
                            .body;
                        exprs.insert(insert_at, guard);
                        insert_at += 1;
                        has_one_nil_names.push(name.to_string());
                    }
                    // Skip past unsaved-owner early-return guard if present.
                    if insert_at < exprs.len()
                        && matches!(&*exprs[insert_at].node, ExprNode::If { then_branch, .. } if matches!(&*then_branch.node, ExprNode::Return { .. }))
                    {
                        insert_at += 1;
                    }
                    if has_peer_batch {
                        let nil_branch = if upgraded_nil_cache {
                            format!("if defined?(::Db) && ::Db.respond_to?(:write_generation) && (!::Db.respond_to?(:_current_scopes) || ::Db._current_scopes.nil?) && (!::Db.respond_to?(:active_db_pool) || ::Db.active_db_pool.nil?) && (!::ActiveRecord::Base.respond_to?(:_rh_active_secondary_pool) || ::ActiveRecord::Base._rh_active_secondary_pool.nil?)\n          @{name}_nil_wgen = ::Db.write_generation\n          @{name}_nil_snap = ::Db.respond_to?(:read_snapshot_token) ? ::Db.read_snapshot_token : nil\n          if @{name}_nil_snap\n            @{name}_nil_dv_conn = nil\n            @{name}_nil_dv = nil\n          elsif ::Db.respond_to?(:current_data_version_handle)\n            @{name}_nil_dv_conn = ::Db.current_data_version_handle\n            @{name}_nil_dv = @{name}_nil_dv_conn ? ::Db.current_data_version : nil\n          else\n            @{name}_nil_dv_conn = nil\n            @{name}_nil_dv = ::Db.respond_to?(:current_data_version) ? ::Db.current_data_version : nil\n          end\n        end\n        return nil")
                        } else {
                            format!("_preload_{name}(nil)\n        return @{name}_cache")
                        };
                        let src = format!(
                            "def _p\n  if !::Fiber[:__rh_peer_map].nil? && !@{ok}.nil? && @{ok} != 0 && @{ok} != \"\"\n    __rh_pv = self.class._rh_peer_batch_lookup(self, :{name}, @{ok}, :{ok})\n    unless __rh_pv.equal?(::ActiveRecord::Base::RH_PEER_MISS)\n      if __rh_pv.nil?\n        {nil_branch}\n      else\n        _preload_{name}(__rh_pv)\n        return @{name}_cache\n      end\n    end\n  end\nend\n"
                        );
                        let hook = crate::runtime_src::parse_methods(&src)
                            .expect("record_reads: has_one peer hook parses")
                            .remove(0)
                            .body;
                        exprs.insert(insert_at, hook);
                    }
                }
            }
            crate::dialect::Association::HasMany { primary_key, through: None, scope: None, .. } if has_peer_batch => {
                let ok = primary_key.as_ref().map(|s| s.as_str()).unwrap_or("id");
                if let Some(reader) = lc.methods_mut().find(|m| {
                    m.receiver == MethodReceiver::Instance && m.name.as_str() == name && m.params.is_empty()
                }) && let ExprNode::Seq { exprs } = &mut *reader.body.node
                {
                    // Find `return ActiveRecord::Relation._association_proxy(...) if @<name>_loaded`.
                    let proxy_ret_pos = exprs.iter().position(|e| {
                        matches!(
                            &*e.node,
                            ExprNode::If { cond, then_branch, .. }
                                if matches!(&*cond.node, ExprNode::Ivar { name: iv } if iv.as_str() == format!("{name}_loaded"))
                                    && matches!(&*then_branch.node, ExprNode::Return { value } if matches!(&*value.node, ExprNode::Send { method, .. } if method.as_str() == "_association_proxy"))
                        )
                    });
                    if let Some(pos) = proxy_ret_pos
                        && let ExprNode::If { then_branch, .. } = &*exprs[pos].node
                        && let ExprNode::Return { value: proxy_call } = &*then_branch.node
                    {
                        let proxy_expr = proxy_call.clone();
                        let mut insert_at = pos + 1;
                        if insert_at < exprs.len()
                            && matches!(&*exprs[insert_at].node, ExprNode::If { then_branch, .. } if matches!(&*then_branch.node, ExprNode::Return { .. }))
                        {
                            insert_at += 1;
                        }
                        let src = format!(
                            "def _p\n  if !::Fiber[:__rh_peer_map].nil? && !@{ok}.nil? && @{ok} != 0 && @{ok} != \"\" && (!instance_variable_defined?(:@__held_{name}) || @__held_{name}.nil? || @__held_{name}.empty?)\n    __rh_pv = self.class._rh_peer_batch_lookup(self, :{name}, @{ok}, :{ok})\n    unless __rh_pv.equal?(::ActiveRecord::Base::RH_PEER_MISS)\n      _preload_{name}(__rh_pv.nil? ? [] : __rh_pv)\n      return RH_PEER_PROXY_PLACEHOLDER\n    end\n  end\nend\n"
                        );
                        let mut hook = crate::runtime_src::parse_methods(&src)
                            .expect("record_reads: has_many peer hook parses")
                            .remove(0)
                            .body;
                        fn replace_proxy(e: &mut Expr, with: &Expr) {
                            if matches!(&*e.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "RH_PEER_PROXY_PLACEHOLDER") {
                                *e = with.clone();
                                return;
                            }
                            e.node.for_each_child_mut(&mut |c| replace_proxy(c, with));
                        }
                        replace_proxy(&mut hook, &proxy_expr);
                        exprs.insert(insert_at, hook);
                    }
                }
            }
            _ => {}
        }
    }

    // 3. Clear `@<name>_nil_wgen = nil` on `_adapter_reload`, `reload_<name>`, and `reset_<name>`.
    if !has_one_nil_names.is_empty() {
        for name in &has_one_nil_names {
            let reload_name = format!("reload_{name}");
            let reset_name = format!("reset_{name}");
            let clear_src = format!("def _c\n  @{name}_nil_wgen = nil\n  @{name}_nil_snap = nil\n  @{name}_nil_dv = nil\n  @{name}_nil_dv_conn = nil\nend\n");
            let clear_stmt = crate::runtime_src::parse_methods(&clear_src)
                .expect("record_reads: nil wgen clear parses")
                .remove(0)
                .body;
            for target_name in [reload_name.as_str(), reset_name.as_str(), "_adapter_reload"] {
                if let Some(m) = lc.methods_mut().find(|m| {
                    m.receiver == MethodReceiver::Instance && m.name.as_str() == target_name
                }) {
                    let old = std::mem::replace(&mut m.body, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }));
                    m.body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![clear_stmt.clone(), old] });
                }
            }
        }
    }
}

/// On CRuby, avoid allocating a fresh `[]` per empty parent during `has_many`
/// batch preloading (`r._preload_<name>(grouped[r.<ok>] || [])`) when the
/// association already uses a lazy `__<name>_cache` (`@<name>_cache ||= []`)
/// reader. Passes `grouped[r.<ok>]` (nil on empty) and guards the inverse
/// seating loop in `_preload_<name>(list)` with `unless list.nil?`.
fn optimize_lazy_empty_has_many_preloads(lc: &mut LibraryClass) {
    if lc.is_module {
        return;
    }
    let lazy_assocs: HashSet<String> = lc
        .methods()
        .filter(|m| m.receiver == MethodReceiver::Instance && m.params.is_empty())
        .filter_map(|m| {
            m.name
                .as_str()
                .strip_prefix("__")
                .and_then(|s| s.strip_suffix("_cache"))
                .map(|s| s.to_string())
        })
        .collect();
    if lazy_assocs.is_empty() {
        return;
    }
    let mut guarded_setters: HashSet<String> = HashSet::default();
    for m in lc.methods_mut() {
        if m.receiver != MethodReceiver::Instance || !m.name_span.is_synthetic() || m.params.len() != 1 {
            continue;
        }
        let Some(assoc) = m.name.as_str().strip_prefix("_preload_") else { continue };
        if !lazy_assocs.contains(assoc) {
            continue;
        }
        let param_name = m.params[0].name.clone();
        // Guard any `<param>.each { ... }` statement inside `_preload_<assoc>(list)` with `unless list.nil?`.
        let mut ok = true;
        if let ExprNode::Seq { exprs } = &mut *m.body.node {
            for stmt in exprs.iter_mut() {
                if let ExprNode::Send { recv: Some(r), method, .. } = &*stmt.node
                    && matches!(&*r.node, ExprNode::Var { name, .. } if name == &param_name)
                {
                    if method.as_str() == "each" {
                        let s = stmt.span;
                        let orig = stmt.clone();
                        let is_nil = Expr::new(
                            s,
                            ExprNode::Send {
                                recv: Some(Expr::new(
                                    s,
                                    ExprNode::Var { id: crate::ident::VarId(0), name: param_name.clone() },
                                )),
                                method: Symbol::from("nil?"),
                                args: Vec::new(),
                                block: None,
                                parenthesized: false,
                            },
                        );
                        *stmt = Expr::new(
                            s,
                            ExprNode::If {
                                cond: is_nil,
                                then_branch: Expr::new(s, ExprNode::Lit { value: Literal::Nil }),
                                else_branch: orig,
                            },
                        );
                    } else {
                        ok = false;
                    }
                }
            }
        }
        if ok {
            guarded_setters.insert(assoc.to_string());
        }
    }
    if guarded_setters.is_empty() {
        return;
    }
    fn strip_empty_array_fallback(expr: &mut Expr, guarded_setters: &HashSet<String>) {
        if let ExprNode::Send { recv: Some(_), method, args, block: None, .. } = &mut *expr.node
            && args.len() == 1
            && let Some(assoc) = method.as_str().strip_prefix("_preload_")
            && guarded_setters.contains(assoc)
            && let ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } = &*args[0].node
            && matches!(&*right.node, ExprNode::Array { elements, .. } if elements.is_empty())
        {
            args[0] = left.clone();
            return;
        }
        expr.node.for_each_child_mut(&mut |c| strip_empty_array_fallback(c, guarded_setters));
    }
    for m in lc.methods_mut() {
        if m.receiver == MethodReceiver::Class
            && m.name_span.is_synthetic()
            && (m.name.as_str().starts_with("_preload_batch_")
                || m.name.as_str() == "_preload_filtered_direct")
        {
            strip_empty_array_fallback(&mut m.body, &guarded_setters);
        }
    }
}

fn is_db_const(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Db")
}

fn expr_mentions_var(expr: &Expr, name: &Symbol) -> bool {
    let mut found = matches!(&*expr.node, ExprNode::Var { name: n, .. } if n == name);
    if !found {
        expr.node.for_each_child(&mut |child| {
            if !found {
                found = expr_mentions_var(child, name);
            }
        });
    }
    found
}

/// On CRuby, rewrite folded multi-row `Db.prepare(sql)` + `results = []` +
/// `while Db.step?(stmt); results << Target.from_stmt(stmt); end` +
/// `Db.finalize(stmt)` sequences (with no `Db.bind_*` calls) into
/// `Target._hydrate_all(sql)` so unscoped `has_many` lazy readers and folded
/// `where` queries hit bulk `Db._fetch_rows` + `_hydrate_from_row` (and Rubun's
/// direct C SQLite hydrator).
fn rewrite_folded_multi_hydrate(expr: &mut Expr, hydrate_all_models: &HashSet<ClassId>) {
    expr.node
        .for_each_child_mut(&mut |child| rewrite_folded_multi_hydrate(child, hydrate_all_models));
    let ExprNode::Seq { exprs } = expr.node.as_mut() else { return };
    let mut i = 0;
    while i + 3 < exprs.len() {
        let matched = (|| {
            let ExprNode::Assign {
                target: LValue::Var { name: stmt_var, .. },
                value: prep_val,
            } = &*exprs[i].node
            else {
                return None;
            };
            let ExprNode::Send {
                recv: Some(prep_recv),
                method: prep_method,
                args: prep_args,
                block: None,
                ..
            } = &*prep_val.node
            else {
                return None;
            };
            if !is_db_const(prep_recv) || prep_method.as_str() != "prepare" || prep_args.len() != 1 {
                return None;
            }
            let ExprNode::Assign {
                target: LValue::Var { id: res_id, name: res_var },
                value: init_val,
            } = &*exprs[i + 1].node
            else {
                return None;
            };
            if !matches!(&*init_val.node, ExprNode::Array { elements, .. } if elements.is_empty()) {
                return None;
            }
            let ExprNode::While { cond, body, until_form: false } = &*exprs[i + 2].node else {
                return None;
            };
            let ExprNode::Send {
                recv: Some(step_recv),
                method: step_method,
                args: step_args,
                block: None,
                ..
            } = &*cond.node
            else {
                return None;
            };
            if !is_db_const(step_recv)
                || step_method.as_str() != "step?"
                || step_args.len() != 1
                || !matches!(&*step_args[0].node, ExprNode::Var { name, .. } if name == stmt_var)
            {
                return None;
            }
            let push_expr = match &*body.node {
                ExprNode::Seq { exprs: body_exprs } if body_exprs.len() == 1 => &body_exprs[0],
                _ => body,
            };
            let ExprNode::Send {
                recv: Some(push_recv),
                method: push_method,
                args: push_args,
                block: None,
                ..
            } = &*push_expr.node
            else {
                return None;
            };
            if push_method.as_str() != "<<"
                || push_args.len() != 1
                || !matches!(&*push_recv.node, ExprNode::Var { name, .. } if name == res_var)
            {
                return None;
            }
            let ExprNode::Send {
                recv: Some(from_recv),
                method: from_method,
                args: from_args,
                block: None,
                ..
            } = &*push_args[0].node
            else {
                return None;
            };
            if from_method.as_str() != "from_stmt"
                || from_args.len() != 1
                || !matches!(&*from_args[0].node, ExprNode::Var { name, .. } if name == stmt_var)
            {
                return None;
            }
            let ExprNode::Const { path: target_path } = &*from_recv.node else {
                return None;
            };
            let target_id = ClassId(Symbol::from(
                target_path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"),
            ));
            if !hydrate_all_models.contains(&target_id) {
                return None;
            }
            let ExprNode::Send {
                recv: Some(fin_recv),
                method: fin_method,
                args: fin_args,
                block: None,
                ..
            } = &*exprs[i + 3].node
            else {
                return None;
            };
            if !is_db_const(fin_recv)
                || fin_method.as_str() != "finalize"
                || fin_args.len() != 1
                || !matches!(&*fin_args[0].node, ExprNode::Var { name, .. } if name == stmt_var)
            {
                return None;
            }
            if exprs[i + 4..].iter().any(|e| expr_mentions_var(e, stmt_var)) {
                return None;
            }
            Some((prep_args[0].clone(), target_path.clone(), *res_id, res_var.clone()))
        })();
        if let Some((sql_expr, target_path, res_id, res_var)) = matched {
            let s = Span::synthetic();
            let hydrate_call = Expr::new(
                s,
                ExprNode::Send {
                    recv: Some(Expr::new(s, ExprNode::Const { path: target_path })),
                    method: Symbol::from("_hydrate_all"),
                    args: vec![sql_expr],
                    block: None,
                    parenthesized: true,
                },
            );
            let assign = Expr::new(
                s,
                ExprNode::Assign {
                    target: LValue::Var { id: res_id, name: res_var },
                    value: hydrate_call,
                },
            );
            // Always keep any trailing `res_var` expression (`exprs[i + 4]`):
            // assigning preserves `res_var` for enclosing scopes while the
            // trailing read avoids Ruby `-wc` "assigned but unused variable"
            // warnings when `res_var` is the tail return value.
            exprs.splice(i..=i + 3, [assign]);
        }
        i += 1;
    }
}
