//! Static type-hint JSON emitter (`type_hints.json`, schema v1) for `rubun-rs compile --type-hints`.
//!
//! Exports Roundhouse's compiler-known ActiveRecord schema columns, associations,
//! scopes, lowered model/controller/view/library method signatures, and inferred
//! ivar types into Rubun's tool-agnostic schema v1 format. Every hint remains
//! optimistic and runtime-guarded inside Rubun (`RubunArIC` / `RubunDirectCache`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::det::HashSet;

use serde::Serialize;
use serde_json::{Value, json};

use crate::App;
use crate::dialect::{Association, LibraryClass, MethodReceiver, Model, ModelBodyItem};
use crate::emit::EmittedFile;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::schema::ColumnType;
use crate::ty::{ParamKind, Ty};

#[derive(Serialize)]
struct TypeHintsDoc {
    schema_version: u32,
    generator: &'static str,
    classes: BTreeMap<String, ClassHint>,
    erb_templates: BTreeMap<String, Value>,
}

#[derive(Default, Serialize)]
struct ClassHint {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    superclass: Option<String>,
    closed_subclasses: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    ar_columns: BTreeMap<String, ColHint>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    ivars: BTreeMap<String, Value>,
    #[serde(skip)]
    conflicted_ivars: HashSet<String>,
    methods: ClassMethodsHint,
}

#[derive(Serialize)]
struct ColHint {
    #[serde(rename = "type")]
    col_type: Value,
    nullable: bool,
}

#[derive(Default, Serialize)]
struct ClassMethodsHint {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    instance: BTreeMap<String, MethodHint>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    singleton: BTreeMap<String, MethodHint>,
}

#[derive(Serialize)]
struct MethodHint {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    params: Vec<ParamHint>,
    #[serde(rename = "return")]
    return_type: Value,
}

#[derive(Serialize)]
struct ParamHint {
    name: String,
    kind: &'static str,
    #[serde(rename = "type")]
    param_type: Value,
}

fn ensure_class<'a>(
    classes: &'a mut BTreeMap<String, ClassHint>,
    name: &str,
    default_kind: &str,
) -> &'a mut ClassHint {
    classes.entry(name.to_string()).or_insert_with(|| ClassHint {
        kind: default_kind.to_string(),
        superclass: None,
        closed_subclasses: false,
        ar_columns: BTreeMap::new(),
        ivars: BTreeMap::new(),
        conflicted_ivars: HashSet::default(),
        methods: ClassMethodsHint::default(),
    })
}

fn ty_to_json(ty: &Ty) -> Option<Value> {
    match ty {
        Ty::Int => Some(json!("integer")),
        Ty::Float => Some(json!("float")),
        Ty::Bool => Some(json!("bool")),
        Ty::Str => Some(json!("string")),
        Ty::Sym => Some(json!("symbol")),
        Ty::Date => Some(json!("date")),
        Ty::Time => Some(json!("time")),
        Ty::Nil => Some(json!("nil")),
        Ty::SelfInstance => Some(json!("self_instance")),
        Ty::Relation { of } => Some(json!({ "relation": of.0.as_str() })),
        Ty::Array { elem } => {
            let inner = ty_to_json(elem).unwrap_or_else(|| json!("untyped"));
            Some(json!({ "array": inner }))
        }
        Ty::Hash { key, value } => {
            let k = ty_to_json(key).unwrap_or_else(|| json!("untyped"));
            let v = ty_to_json(value).unwrap_or_else(|| json!("untyped"));
            Some(json!({ "hash": [k, v] }))
        }
        Ty::Class { id, .. } => match id.0.as_str() {
            "Integer" => Some(json!("integer")),
            "Float" => Some(json!("float")),
            "String" => Some(json!("string")),
            "Symbol" => Some(json!("symbol")),
            "Date" => Some(json!("date")),
            "Time" | "DateTime" | "ActiveSupport::TimeWithZone" => Some(json!("time")),
            "TrueClass" | "FalseClass" => Some(json!("bool")),
            "NilClass" => Some(json!("nil")),
            "ActiveSupport::SafeBuffer" => Some(json!("safe_buffer")),
            "Object" | "BasicObject" | "" => None,
            other => Some(json!({ "class": other })),
        },
        Ty::Union { variants } => {
            let mut out: Vec<Value> = Vec::new();
            for v in variants.iter() {
                if matches!(v, Ty::Bottom) {
                    continue;
                }
                let mapped = ty_to_json(v)?;
                if !out.contains(&mapped) {
                    out.push(mapped);
                }
            }
            match out.len() {
                0 => None,
                1 => out.pop(),
                _ => Some(json!({ "union": out })),
            }
        }
        Ty::Untyped | Ty::Var { .. } | Ty::Tuple { .. } | Ty::Record { .. } | Ty::Fn(_) | Ty::Bottom => {
            None
        }
    }
}

fn param_kind_str(kind: &ParamKind) -> &'static str {
    match kind {
        ParamKind::Required => "req",
        ParamKind::Optional => "opt",
        ParamKind::Rest => "rest",
        ParamKind::Keyword { required: true } => "keyreq",
        ParamKind::Keyword { required: false } => "key",
        ParamKind::KeywordRest => "keyrest",
        ParamKind::Block => "block",
    }
}

/// Collect columns on `model` whose Ruby reader does NOT return the raw schema
/// column type (e.g. `serialize`, `store`, `typed_store`, `encrypts`, `has_one_attached`).
fn non_raw_column_names(model: &Model) -> HashSet<String> {
    let mut skip = HashSet::default();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if matches!(
            method.as_str(),
            "serialize" | "store" | "typed_store" | "store_accessor" | "encrypts"
        ) {
            for arg in args {
                match &*arg.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => {
                        skip.insert(value.as_str().to_string());
                    }
                    ExprNode::Lit { value: Literal::Str { value } } => {
                        skip.insert(value.clone());
                    }
                    _ => {}
                }
            }
        }
    }
    skip
}

fn is_internal_method_name(name: &str) -> bool {
    name.starts_with("__rh_")
        || name.starts_with("_preload_")
        || name.starts_with("_adapter_")
        || name.starts_with("_hydrate_")
        || name.starts_with("_from_stmt_")
        || name.starts_with("_eager_")
        || name.starts_with("_inverse_")
        || name.starts_with("_rh_")
        || name.starts_with("__held_")
        || name.starts_with("__hold_")
        || name.starts_with("__push_")
        || name.starts_with("__autosave_")
        || name.starts_with("_autosave_")
        || name.starts_with("_missing_")
        || name.starts_with("_join_")
        || name.starts_with("_note_")
        || name.starts_with("_dirty_")
        || name.starts_with("_save_in_list")
        || name.starts_with("_set_inverse_")
        || name.starts_with("_columns_sql")
        || name.starts_with("_attributes_snapshot")
        || name.starts_with("_typed_store_")
        || name.starts_with("_association_")
        || name.starts_with("_default_scope")
}

fn record_ivar(ivars: &mut BTreeMap<String, Option<Value>>, name: &str, ty: Value) {
    let key = if name.starts_with('@') { name.to_string() } else { format!("@{name}") };
    match ivars.get(&key) {
        None => {
            ivars.insert(key, Some(ty));
        }
        Some(Some(existing)) if existing == &ty => {}
        Some(_) => {
            ivars.insert(key, None);
        }
    }
}

fn collect_ivar_assignments(
    expr: &Expr,
    param_types: &BTreeMap<String, Value>,
    ivars: &mut BTreeMap<String, Option<Value>>,
) {
    if let ExprNode::Assign { target: LValue::Ivar { name }, value } = &*expr.node {
        let iv_name = name.as_str();
        if !iv_name.starts_with("__")
            && !iv_name.ends_with("_cache")
            && !iv_name.ends_with("_loaded")
            && !iv_name.ends_with("_raw")
            && !iv_name.ends_with("_defined")
        {
            let inferred = value
                .ty
                .as_ref()
                .and_then(ty_to_json)
                .or_else(|| match &*value.node {
                    ExprNode::Var { name: vn, .. } => param_types.get(vn.as_str()).cloned(),
                    _ => None,
                });
            if let Some(ty) = inferred {
                if ty != json!("nil") && ty != json!("untyped") {
                    record_ivar(ivars, iv_name, ty);
                }
            }
        }
    }
    expr.node.for_each_child(&mut |child| collect_ivar_assignments(child, param_types, ivars));
}

fn populate_from_library_class(
    classes: &mut BTreeMap<String, ClassHint>,
    lc: &LibraryClass,
    is_view: bool,
) {
    if lc.is_file_constants() {
        return;
    }
    let name = lc.name.0.as_str();
    if name.is_empty() || name.starts_with("__") {
        return;
    }
    let default_kind = if lc.is_module { "module" } else { "class" };
    let mut ivar_acc: BTreeMap<String, Option<Value>> = BTreeMap::new();

    {
        let entry = ensure_class(classes, name, default_kind);
        if entry.superclass.is_none() {
            if let Some(parent) = &lc.parent {
                entry.superclass = Some(parent.0.as_str().to_string());
            } else if lc.data_define().is_some() {
                entry.superclass = Some("Data".to_string());
            }
        }
        // Populate existing ivars so conflicts merge conservatively.
        for (k, v) in &entry.ivars {
            ivar_acc.insert(k.clone(), Some(v.clone()));
        }
    }

    let mut inst_updates: Vec<(String, MethodHint, bool)> = Vec::new();
    let mut sing_updates: Vec<(String, MethodHint, bool)> = Vec::new();

    for m in lc.methods() {
        let mname = m.name.as_str();
        if is_internal_method_name(mname) {
            continue;
        }
        let mut params_out: Vec<ParamHint> = Vec::new();
        let mut param_types_map: BTreeMap<String, Value> = BTreeMap::new();
        let mut has_typed_param = false;

        if let Some(Ty::Fn(sig)) = &m.signature {
            for (idx, p) in sig.params.iter().enumerate() {
                let pname = m
                    .params
                    .get(idx)
                    .map(|mp| mp.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| p.name.as_str());
                if pname.is_empty() {
                    continue;
                }
                let pty = if is_view && mname.ends_with("_into") && idx == 0 && pname == "io" {
                    json!("string")
                } else {
                    ty_to_json(&p.ty).unwrap_or_else(|| json!("untyped"))
                };
                if pty != json!("untyped") {
                    has_typed_param = true;
                    param_types_map.insert(pname.to_string(), pty.clone());
                }
                params_out.push(ParamHint {
                    name: pname.to_string(),
                    kind: param_kind_str(&p.kind),
                    param_type: pty,
                });
            }
        } else if is_view && mname.ends_with("_into") {
            for (idx, mp) in m.params.iter().enumerate() {
                let pname = mp.name.as_str();
                if pname.is_empty() {
                    continue;
                }
                let pty = if idx == 0 && pname == "io" {
                    has_typed_param = true;
                    json!("string")
                } else {
                    json!("untyped")
                };
                params_out.push(ParamHint {
                    name: pname.to_string(),
                    kind: param_kind_str(&mp.ty_kind()),
                    param_type: pty,
                });
            }
        }

        if m.receiver == MethodReceiver::Instance {
            collect_ivar_assignments(&m.body, &param_types_map, &mut ivar_acc);
        }

        let ret_ty = m
            .signature
            .as_ref()
            .and_then(|s| match s {
                Ty::Fn(fn_ty) => ty_to_json(&fn_ty.ret),
                _ => None,
            })
            .or_else(|| {
                if is_view && m.receiver == MethodReceiver::Class {
                    if mname.ends_with("_into") {
                        Some(json!("nil"))
                    } else {
                        Some(json!("string"))
                    }
                } else {
                    None
                }
            })
            .unwrap_or_else(|| json!("untyped"));

        if !has_typed_param && ret_ty == json!("untyped") {
            continue;
        }

        let hint = MethodHint { params: params_out, return_type: ret_ty };
        let user_defined = !m.name_span.is_synthetic();
        if m.receiver == MethodReceiver::Class {
            sing_updates.push((mname.to_string(), hint, user_defined));
        } else {
            inst_updates.push((mname.to_string(), hint, user_defined));
        }
    }

    let entry = ensure_class(classes, name, default_kind);
    for (k, v) in ivar_acc {
        if entry.conflicted_ivars.contains(&k) {
            continue;
        }
        match v {
            Some(ty) => match entry.ivars.get(&k) {
                Some(prev) if prev != &ty => {
                    entry.ivars.remove(&k);
                    entry.conflicted_ivars.insert(k);
                }
                _ => {
                    entry.ivars.insert(k, ty);
                }
            },
            None => {
                entry.ivars.remove(&k);
                entry.conflicted_ivars.insert(k);
            }
        }
    }
    for (mname, hint, user_defined) in inst_updates {
        let should_insert = match entry.methods.instance.get(&mname) {
            None => true,
            Some(prev) => {
                hint.return_type != json!("untyped")
                    && (user_defined || prev.return_type == json!("untyped"))
            }
        };
        if should_insert {
            entry.methods.instance.insert(mname, hint);
        }
    }
    for (mname, hint, user_defined) in sing_updates {
        let should_insert = match entry.methods.singleton.get(&mname) {
            None => true,
            Some(prev) => {
                hint.return_type != json!("untyped")
                    && (user_defined || prev.return_type == json!("untyped"))
            }
        };
        if should_insert {
            entry.methods.singleton.insert(mname, hint);
        }
    }
}

pub(super) fn emit_type_hints(
    app: &App,
    model_lcs: &[LibraryClass],
    controller_lcs: &[LibraryClass],
    view_lcs: &[LibraryClass],
) -> EmittedFile {
    let mut classes: BTreeMap<String, ClassHint> = BTreeMap::new();

    // 1. ActiveRecord models from schema + associations + scopes (highest fidelity).
    for model in &app.models {
        let mname = model.name.0.as_str();
        let entry = ensure_class(&mut classes, mname, "ar_model");
        entry.kind = "ar_model".to_string();
        if let Some(parent) = &model.parent {
            entry.superclass = Some(parent.0.as_str().to_string());
        }
        let non_raw = non_raw_column_names(model);
        let custom_readers: HashSet<&str> = model
            .methods()
            .filter(|m| m.receiver == MethodReceiver::Instance)
            .map(|m| m.name.as_str())
            .collect();
        if let Some(table) = app.schema.tables.get(&model.table.0) {
            for col in &table.columns {
                let cname = col.name.as_str();
                if model.enums.contains_key(&col.name) {
                    if !custom_readers.contains(cname) {
                        let ret = if col.nullable {
                            json!({ "union": ["string", "nil"] })
                        } else {
                            json!("string")
                        };
                        entry.methods.instance.insert(
                            cname.to_string(),
                            MethodHint { params: Vec::new(), return_type: ret },
                        );
                    }
                    continue;
                }
                if non_raw.contains(cname) {
                    continue;
                }
                let mapped = match &col.col_type {
                    ColumnType::Integer | ColumnType::BigInt | ColumnType::Reference { .. } => {
                        Some(json!("integer"))
                    }
                    ColumnType::Float => Some(json!("float")),
                    ColumnType::String { .. }
                    | ColumnType::Text
                    | ColumnType::Uuid
                    | ColumnType::Binary => Some(json!("string")),
                    ColumnType::Boolean => Some(json!("bool")),
                    ColumnType::Date => Some(json!("date")),
                    ColumnType::DateTime | ColumnType::Time => Some(json!("time")),
                    ColumnType::Decimal { .. }
                    | ColumnType::Json
                    | ColumnType::Jsonb
                    | ColumnType::Hstore
                    | ColumnType::Clock
                    | ColumnType::Interval => None,
                };
                if let Some(col_type) = mapped {
                    let col_type = if col.array_stored {
                        json!({ "array": col_type })
                    } else {
                        col_type
                    };
                    entry.ar_columns.insert(
                        cname.to_string(),
                        ColHint { col_type, nullable: !col.refuses_null() },
                    );
                }
            }
        }
        for assoc in model.associations() {
            match assoc {
                Association::BelongsTo { name, target, optional, polymorphic, .. } => {
                    if *polymorphic {
                        continue;
                    }
                    let t = json!({ "class": target.0.as_str() });
                    let ret = if *optional { json!({ "union": [t, "nil"] }) } else { t };
                    entry.methods.instance.insert(
                        name.as_str().to_string(),
                        MethodHint { params: Vec::new(), return_type: ret },
                    );
                }
                Association::HasOne { name, target, .. } => {
                    let ret = json!({ "union": [{ "class": target.0.as_str() }, "nil"] });
                    entry.methods.instance.insert(
                        name.as_str().to_string(),
                        MethodHint { params: Vec::new(), return_type: ret },
                    );
                }
                Association::HasMany { name, target, .. }
                | Association::HasAndBelongsToMany { name, target, .. } => {
                    entry.methods.instance.insert(
                        name.as_str().to_string(),
                        MethodHint {
                            params: Vec::new(),
                            return_type: json!({ "relation": target.0.as_str() }),
                        },
                    );
                }
            }
        }
        for scope in model.scopes() {
            entry.methods.singleton.insert(
                scope.name.as_str().to_string(),
                MethodHint {
                    params: Vec::new(),
                    return_type: json!({ "relation": mname }),
                },
            );
        }
    }

    // 2. Lowered models, controllers, library classes (services, MCP tools, helpers, Data.define),
    //    and lowered view modules (`Views::*`).
    for lc in model_lcs {
        populate_from_library_class(&mut classes, lc, false);
    }
    for lc in &app.library_classes {
        populate_from_library_class(&mut classes, lc, false);
    }
    for lc in controller_lcs {
        populate_from_library_class(&mut classes, lc, false);
    }
    for lc in view_lcs {
        populate_from_library_class(&mut classes, lc, true);
    }

    // Drop classes carrying no useful hints at all.
    classes.retain(|_, ch| {
        !ch.ar_columns.is_empty()
            || !ch.ivars.is_empty()
            || !ch.methods.instance.is_empty()
            || !ch.methods.singleton.is_empty()
    });

    let doc = TypeHintsDoc {
        schema_version: 1,
        generator: "roundhouse",
        classes,
        erb_templates: BTreeMap::new(),
    };
    let mut content = serde_json::to_string_pretty(&doc)
        .expect("type_hints: JSON serialization of static type hints must succeed");
    content.push('\n');
    EmittedFile { path: PathBuf::from("type_hints.json"), content }
}
