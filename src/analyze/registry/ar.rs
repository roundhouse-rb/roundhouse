//! ActiveRecord literal base class, the `CollectionProxy` runtime helper,
//! the `ActiveRecord::AdapterInterface` contract, and the `Arel` node
//! family. Extracted verbatim from `Analyzer::with_adapter`.

use crate::det::HashMap;

use crate::analyze::ClassInfo;
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

/// `Model.connection` / `ActiveRecord::Base.connection` — the raw-SQL
/// connection the runtime implements (`runtime/ruby/active_record/
/// connection.rb`).
pub(in crate::analyze) fn connection_ty() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("ActiveRecord::Connection")), args: vec![].into() }
}

/// `Model.current_transaction` — Rails 7.2's handle on the open
/// transaction, whose `after_commit` the runtime implements
/// (`runtime/ruby/active_record/connection.rb`).
pub(in crate::analyze) fn transaction_ty() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("ActiveRecord::Transaction")), args: vec![].into() }
}

/// `ActiveRecord::Connection` and `ActiveRecord::Result`, read from the
/// runtime's own signatures rather than restated here, so the analyzer
/// knows exactly the surface both lanes implement. `connection` used to
/// answer `Untyped`, which made every raw-SQL row gradual: lobsters'
/// `exec_query(sql).first.symbolize_keys!` could not be grounded
/// because nothing knew the row was a `Hash[String, _]`. A call beyond
/// the declared surface is now a visible gap instead of a silent one.
fn register_connection_surface(classes: &mut HashMap<ClassId, ClassInfo>) {
    const RBS: &str = include_str!("../../../runtime/ruby/active_record/connection.rbs");
    let Ok(parsed) = crate::rbs::parse_app_signatures(RBS) else { return };
    for name in [
        "ActiveRecord::Connection",
        "ActiveRecord::Result",
        "ActiveRecord::Transaction",
        "ActiveRecord::SchemaCache",
        "ActiveRecord::Column",
        "ActiveRecord::ConnectionAdapters::ConnectionHandler",
        // `raw_connection`'s: the pg gem's `exec_params` and the sqlite3
        // gem's `transaction` (#2168).
        "ActiveRecord::RawConnection",
    ] {
        let id = ClassId(Symbol::from(name));
        let Some(methods) = parsed.get(&id) else { continue };
        let cls = classes.entry(id).or_default();
        for (m, ty) in methods {
            cls.instance_methods.entry(m.clone()).or_insert_with(|| ty.clone());
        }
    }
    // Beyond what the runtime implements, the connection a program gets is
    // Rails' `AbstractAdapter`, and code that reaches for the adapter
    // (`quote_column_name` in a hand-built query, `transaction_open?` in a
    // guard) calls its documented surface. Those names were reported as
    // unknown methods of `ActiveRecord::Connection`. The runtime's own
    // signatures above win where both speak; what is added has plain Ruby
    // result types, and the adapter objects it hands out (the transaction
    // manager, the pool, the current transaction) stay untyped.
    let str = Ty::Str;
    let untyped_rows = Ty::Array { elem: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }) };
    let untyped_list = Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) };
    let cls = classes.entry(ClassId(Symbol::from("ActiveRecord::Connection"))).or_default();
    for (name, ty) in [
        ("quote_column_name", str.clone()),
        ("quote_table_name", str.clone()),
        ("quoted_date", str.clone()),
        ("quoted_true", str.clone()),
        ("quoted_false", str.clone()),
        ("transaction_open?", Ty::Bool),
        ("table_exists?", Ty::Bool),
        ("column_exists?", Ty::Bool),
        ("index_exists?", Ty::Bool),
        ("active?", Ty::Bool),
        ("supports_json?", Ty::Bool),
        ("open_transactions", Ty::Int),
        ("select_rows", untyped_rows),
        ("select_values", untyped_list.clone()),
        ("select_one", Ty::Untyped),
        ("select_value", Ty::Untyped),
        ("tables", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
        ("columns", untyped_list.clone()),
        ("indexes", untyped_list),
        ("insert", Ty::Untyped),
        ("update", Ty::Int),
        ("delete", Ty::Int),
        ("transaction", Ty::Untyped),
        ("current_transaction", Ty::Untyped),
        ("transaction_manager", Ty::Untyped),
        ("pool", Ty::Untyped),
        ("raw_connection", Ty::Untyped),
        ("database_version", Ty::Untyped),
    ] {
        cls.instance_methods.entry(Symbol::from(name)).or_insert(ty);
    }
}

/// What a record of no model known here answers, from the runtime's signatures: its class's `primary_key` and
/// `base_class`, and its `id` (orm_adapter's `value.send(value.class.primary_key)` over a record of any model).
fn register_record_key_surface(classes: &mut HashMap<ClassId, ClassInfo>) {
    // The connection reopen's table description, for a record of a model a gem declares (Doorkeeper's
    // `self.class.columns` in its Application mixin), as for the app's models.
    let base = classes.entry(ClassId(Symbol::from("ActiveRecord::Base"))).or_default();
    base.class_methods.entry(Symbol::from("columns")).or_insert_with(|| {
        Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: ClassId(Symbol::from("ActiveRecord::Column")), args: vec![].into() }) }
    });
    base.class_methods.entry(Symbol::from("column_names")).or_insert_with(|| Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    base.class_methods.entry(Symbol::from("attribute_names")).or_insert_with(|| Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    base.class_methods.entry(Symbol::from("quoted_table_name")).or_insert(Ty::Str);
    let raw_conn = classes.entry(ClassId(Symbol::from("ActiveRecord::RawConnection"))).or_default();
    raw_conn.instance_methods.entry(Symbol::from("busy_handler_timeout=")).or_insert(Ty::Int);
    raw_conn.instance_methods.entry(Symbol::from("busy_timeout=")).or_insert(Ty::Int);
    raw_conn.instance_methods.entry(Symbol::from("busy_handler_timeout")).or_insert(Ty::Union {
        variants: vec![Ty::Int, Ty::Nil].into(),
    });
    let type_val = classes.entry(ClassId(Symbol::from("ActiveRecord::Type::Value"))).or_default();
    type_val.instance_methods.entry(Symbol::from("deserialize")).or_insert(Ty::Untyped);
    type_val.instance_methods.entry(Symbol::from("cast")).or_insert(Ty::Untyped);
    const BASE: &str = include_str!("../../../runtime/ruby/active_record/base.rbs");
    const KEYS: &str = include_str!("../../../runtime/spinel/active_record_attribute_keys.rbs");
    const BASE_INSTANCE: &[&str] = &[
        "id",
        "id=",
        "persisted?",
        "new_record?",
        "destroyed?",
        "has_attribute?",
        "attributes",
        "serializable_hash",
        "[]",
        "[]=",
        "errors",
        "to_param",
        "to_key",
        "will_save_change_to_attribute?",
        "attribute_in_database",
        "attribute_before_last_save",
        "attribute_was",
        "attribute_changed?",
        "attribute_previously_was",
        "saved_change_to_attribute?",
        "saved_change_to_attribute",
        "changes_to_save",
        "changes",
        "previous_changes",
        "saved_changes",
        "changed",
        "changed_attributes",
        "changed?",
        "has_changes_to_save?",
        "changes_applied",
        "restore_attributes",
        "id_previously_changed?",
        "saved_change_to_id?",
        "previously_new_record?",
    ];
    let id = ClassId(Symbol::from("ActiveRecord::Base"));
    for (rbs, class_side, instance) in [
        (BASE, &["primary_key", "table_name"][..], BASE_INSTANCE),
        (KEYS, &["base_class"][..], &[][..]),
    ] {
        let Ok(parsed) = crate::rbs::parse_app_signatures(rbs) else { continue };
        let Some(methods) = parsed.get(&id) else { continue };
        let cls = classes.entry(id.clone()).or_default();
        for (m, ty) in methods {
            if class_side.contains(&m.as_str()) {
                cls.class_methods.entry(m.clone()).or_insert_with(|| ty.clone());
            }
            if instance.contains(&m.as_str()) {
                cls.instance_methods.entry(m.clone()).or_insert_with(|| ty.clone());
            }
        }
    }
}

/// `Paperclip::Attachment`, for an app with a `has_attached_file`: the surface the shipped runtime declares, so a call
/// beyond it (`reprocess!`) is an error.
pub(in crate::analyze) fn register_paperclip(classes: &mut HashMap<ClassId, ClassInfo>, stores: bool, bucket: bool) {
    const RBS: &str = include_str!("../../../runtime/gems/paperclip/paperclip.rbs");
    let Ok(parsed) = crate::rbs::parse_app_signatures(RBS) else { return };
    // What a written validation asks of the module itself.
    let module = ClassId(Symbol::from("Paperclip"));
    if let Some(methods) = parsed.get(&module) {
        let cls = classes.entry(module).or_default();
        for name in ["type_among?", "type_allowed?", "type_names", "human_size"].map(Symbol::from) {
            if let Some(ty) = methods.get(&name) {
                cls.class_methods.entry(name).or_insert_with(|| ty.clone());
            }
        }
    }
    let id = ClassId(Symbol::from("Paperclip::Attachment"));
    let Some(methods) = parsed.get(&id) else { return };
    let self_ty = Ty::Class { id: id.clone(), args: vec![].into() };
    let cls = classes.entry(id).or_default();
    cls.class_methods.entry(Symbol::from("new")).or_insert(self_ty);
    cls.class_methods.entry(Symbol::from("defaults=")).or_insert(Ty::Untyped);
    for (m, ty) in methods.iter().filter(|(m, _)| !m.as_str().starts_with('_') && !matches!(m.as_str(), "defaults" | "defaults=")) {
        cls.instance_methods.entry(m.clone()).or_insert_with(|| ty.clone());
    }
    // Each half is shipped only with an attachment it keeps, so a call without one stays an error.
    let mut halves = Vec::new();
    if stores {
        halves.push(include_str!("../../../runtime/gems/paperclip/storing.rbs"));
    }
    if bucket {
        halves.push(include_str!("../../../runtime/gems/paperclip/s3.rbs"));
    }
    for half in halves {
        let Ok(parsed) = crate::rbs::parse_app_signatures(half) else { continue };
        for name in ["Attachment", "IoAdapters", "Source"] {
            let id = ClassId(Symbol::from(format!("Paperclip::{name}")));
            let Some(methods) = parsed.get(&id) else { continue };
            let cls = classes.entry(id).or_default();
            for (m, ty) in methods.iter().filter(|(m, _)| !m.as_str().starts_with('_') && m.as_str() != "initialize") {
                cls.instance_methods.entry(m.clone()).or_insert_with(|| ty.clone());
            }
        }
        let module = ClassId(Symbol::from("Paperclip"));
        if let Some(ty) = parsed.get(&module).and_then(|methods| methods.get(&Symbol::from("io_adapters"))) {
            classes.entry(module).or_default().class_methods.entry(Symbol::from("io_adapters")).or_insert_with(|| ty.clone());
        }
    }
}

/// aws-sdk-s3's classes, as the shipped runtime declares them: a method beyond those is an error.
pub(in crate::analyze) fn register_aws_s3(classes: &mut HashMap<ClassId, ClassInfo>) {
    const RBS: &str = include_str!("../../../runtime/gems/aws_sdk_s3/aws_sdk_s3.rbs");
    let Ok(parsed) = crate::rbs::parse_app_signatures(RBS) else { return };
    for (id, methods) in &parsed {
        let cls = classes.entry(id.clone()).or_default();
        for (m, ty) in methods.iter().filter(|(m, _)| !m.as_str().starts_with('_') && m.as_str() != "initialize") {
            cls.instance_methods.entry(m.clone()).or_insert_with(|| ty.clone());
        }
    }
    let class = |name: &str| ClassId(Symbol::from(name));
    for name in ["Credentials", "S3::Client", "S3::Resource", "S3::Bucket", "S3::Object", "S3::Presigner"] {
        let id = class(&format!("Aws::{name}"));
        let own = Ty::Class { id: id.clone(), args: vec![].into() };
        classes.entry(id).or_default().class_methods.entry(Symbol::from("new")).or_insert(own);
    }
    for name in ["AccessDenied", "Forbidden", "NoSuchBucket", "NoSuchKey", "NotFound", "SlowDown"] {
        classes.entry(class(&format!("Aws::S3::Errors::{name}"))).or_default().parent = Some(class("Aws::S3::Errors::ServiceError"));
    }
    for (name, parent) in [
        ("S3::Errors::ServiceError", "Aws::Errors::ServiceError"),
        ("Errors::ServiceError", "StandardError"),
        ("Errors::MissingCredentialsError", "StandardError"),
        ("Errors::MissingRegionError", "ArgumentError"),
    ] {
        classes.entry(class(&format!("Aws::{name}"))).or_default().parent = Some(class(parent));
    }
}

/// lockbox's module functions, as the shipped runtime declares them, and its errors.
pub(in crate::analyze) fn register_lockbox(classes: &mut HashMap<ClassId, ClassInfo>) {
    const RBS: &str = include_str!("../../../runtime/gems/lockbox/lockbox.rbs");
    let module = ClassId(Symbol::from("Lockbox"));
    if let Some(methods) = crate::rbs::parse_app_signatures(RBS).ok().and_then(|mut parsed| parsed.remove(&module)) {
        classes.entry(module).or_default().class_methods.extend(methods);
    }
    for (name, parent) in [("Lockbox::Error", "StandardError"), ("Lockbox::DecryptionError", "Lockbox::Error")] {
        classes.entry(ClassId(Symbol::from(name))).or_default().parent = Some(ClassId(Symbol::from(parent)));
    }
}

/// activerecord-import's class methods, which every model answers in an app that locks the gem.
pub(in crate::analyze) fn activerecord_import_methods() -> Vec<(Symbol, Ty)> {
    let result = Ty::Class { id: ClassId(Symbol::from(crate::lower::activerecord_import::RESULT)), args: vec![].into() };
    crate::lower::activerecord_import::METHODS.iter().map(|m| (Symbol::from(*m), result.clone())).collect()
}

/// The same on `ActiveRecord::Base` itself, and the Result's readers.
pub(in crate::analyze) fn register_activerecord_import(classes: &mut HashMap<ClassId, ClassInfo>) {
    const RBS: &str = include_str!("../../../runtime/gems/activerecord_import/activerecord_import.rbs");
    let base = classes.entry(ClassId(Symbol::from("ActiveRecord::Base"))).or_default();
    for (method, ty) in activerecord_import_methods() {
        base.class_methods.entry(method).or_insert(ty);
    }
    let result = ClassId(Symbol::from(crate::lower::activerecord_import::RESULT));
    let missing_column = classes.entry(ClassId(Symbol::from("ActiveRecord::Import::MissingColumnError"))).or_default();
    missing_column.parent = Some(ClassId(Symbol::from("StandardError")));
    let Ok(parsed) = crate::rbs::parse_app_signatures(RBS) else { return };
    let Some(methods) = parsed.get(&result) else { return };
    let cls = classes.entry(result).or_default();
    for (m, ty) in methods {
        cls.instance_methods.entry(m.clone()).or_insert_with(|| ty.clone());
    }
}

pub(in crate::analyze) fn register(classes: &mut HashMap<ClassId, ClassInfo>) {
    register_connection_surface(classes);
    register_record_key_surface(classes);
    // `ActiveRecord::Base` itself — the literal base class, called
    // directly as `ActiveRecord::Base.transaction { ... }` and
    // `ActiveRecord::Base.connection.exec_query(...)`. It sits at the
    // end of every model's parent chain but was never registered as a
    // class, so dispatch on the non-model receiver `Class
    // { ActiveRecord::Base }` found nothing and errored. `transaction`
    // runs the block in a DB transaction (return = the block value,
    // not statically tracked) and `connection` hands back a raw
    // connection adapter — both gradual (`Untyped`), exactly mirroring
    // the per-model class-side framework block above. `or_insert` so a
    // real `active_record/base.rb` library file (none in practice)
    // would still win.
    {
        // Prefer `entry().or_default()` so later registration cannot
        // drop methods we seed here. Raw-SQL helpers live in
        // `connection.rbs` / `connection.rb` (`sanitize_sql`,
        // `sanitize_sql_array`, …) — without them on Base, app calls
        // fail `send_dispatch` even though the runtime defines them
        // (#400).
        let base = classes
            .entry(ClassId(Symbol::from("ActiveRecord::Base")))
            .or_default();
        for m in [
            "transaction",
            "uncached",
            "unscoped",
            "establish_connection",
        ] {
            base.class_methods.entry(Symbol::from(m)).or_insert(Ty::Untyped);
        }
        base.class_methods
            .entry(Symbol::from("current_transaction"))
            .or_insert_with(transaction_ty);
        // Which database, and the pool's `with_connection` — served on the
        // ruby family and spinel by runtime/spinel/active_record_db_config.rb.
        base.class_methods
            .entry(Symbol::from("connection_db_config"))
            .or_insert(Ty::Class {
                id: ClassId(Symbol::from("ActiveRecord::DatabaseConfigurations::HashConfig")),
                args: vec![].into(),
            });
        base.class_methods
            .entry(Symbol::from("connection_pool"))
            .or_insert(Ty::Class {
                id: ClassId(Symbol::from("ActiveRecord::ConnectionAdapters::DbPool")),
                args: vec![].into(),
            });
        base.class_methods
            .entry(Symbol::from("connection"))
            .or_insert_with(connection_ty);
        // runtime/ruby/active_record/connection.rb's: the handle, and the block's value with one held for it.
        base.class_methods.entry(Symbol::from("lease_connection")).or_insert_with(connection_ty);
        // The handler, for the one call a request's end makes of it (`clear_active_connections!`).
        base.class_methods.entry(Symbol::from("connection_handler")).or_insert(Ty::Class {
            id: ClassId(Symbol::from("ActiveRecord::ConnectionAdapters::ConnectionHandler")),
            args: vec![].into(),
        });
        base.class_methods.entry(Symbol::from("with_connection")).or_insert(Ty::Untyped);
        base.class_methods.entry(Symbol::from("configurations")).or_insert(Ty::Untyped);
        base.class_methods.entry(Symbol::from("configurations=")).or_insert(Ty::Untyped);
        for m in ["sanitize_sql", "sanitize_sql_array", "sanitize_sql_for_order", "sanitize_sql_like"] {
            base.class_methods.entry(Symbol::from(m)).or_insert(Ty::Str);
        }
        // PaperTrail runtime package (`runtime/gems/paper_trail`): model-side
        // macro and config/record handles. Leave `versions` unregistered on
        // Base so attribution for unmodeled/non-paper-trail models stays intact.
        base.class_methods
            .entry(Symbol::from("has_paper_trail"))
            .or_insert(Ty::Untyped);
        base.class_methods
            .entry(Symbol::from("paper_trail_options"))
            .or_insert(Ty::Hash {
                key: std::sync::Arc::new(Ty::Sym),
                value: std::sync::Arc::new(Ty::Untyped),
            });
        base.class_methods
            .entry(Symbol::from("paper_trail"))
            .or_insert(Ty::Class {
                id: ClassId(Symbol::from("PaperTrail::ModelConfig")),
                args: vec![].into(),
            });
        base.instance_methods
            .entry(Symbol::from("paper_trail"))
            .or_insert(Ty::Class {
                id: ClassId(Symbol::from("PaperTrail::RecordTrail")),
                args: vec![].into(),
            });
        // Association / ActionText macro helpers call these on the
        // literal Base (and on every model via the AR catalog). Seed
        // Base itself so concern bodies typed with `self =
        // ActiveRecord::Base` (sole includer of a load-hook module)
        // do not ledger "lacks a shared runtime" for live AR API.
        base.class_methods
            .entry(Symbol::from("reflect_on_association"))
            .or_insert(Ty::Class {
                id: ClassId(Symbol::from(
                    "ActiveRecord::Reflection::AssociationReflection",
                )),
                args: vec![].into(),
            });
        base.class_methods
            .entry(Symbol::from("strict_loading_by_default"))
            .or_insert(Ty::Bool);
    }

    {
        let config = classes
            .entry(ClassId(Symbol::from("ActiveRecord::DatabaseConfigurations::HashConfig")))
            .or_default();
        for m in ["database", "adapter", "name", "env_name", "schema_dump"] {
            config.instance_methods.entry(Symbol::from(m)).or_insert(Ty::Str);
        }
        config.instance_methods.entry(Symbol::from("configuration_hash")).or_insert(Ty::Untyped);
        for m in ["seeds?", "database_tasks?"] {
            config.instance_methods.entry(Symbol::from(m)).or_insert(Ty::Bool);
        }
        // The block's value: whatever the caller computes from the connection.
        classes
            .entry(ClassId(Symbol::from("ActiveRecord::ConnectionAdapters::DbPool")))
            .or_default()
            .instance_methods
            .entry(Symbol::from("with_connection"))
            .or_insert(Ty::Untyped);
        classes
            .entry(ClassId(Symbol::from("ActiveRecord::ConnectionAdapters::SQLite3Adapter")))
            .or_default()
            .class_methods
            .entry(Symbol::from("resolve_path"))
            .or_insert(Ty::Str);
    }

    // CollectionProxy — the runtime helper transpiled models use
    // for has_many associations. `new(...)` returns an instance;
    // iteration/build/create/count/size live on the instance.
    // Registered under the bare last-segment name because the
    // body-typer instantiates `Const { path }` using `path.last()`
    // — see ExprNode::Const branch in analyze/body/mod.rs.
    let cp_class = ClassId(Symbol::from("CollectionProxy"));
    let mut cp_cls = ClassInfo::default();
    cp_cls.class_methods.insert(
        Symbol::from("new"),
        Ty::Class { id: cp_class.clone(), args: vec![].into() },
    );
    cp_cls.instance_methods.insert(Symbol::from("size"), Ty::Int);
    cp_cls.instance_methods.insert(Symbol::from("length"), Ty::Int);
    cp_cls.instance_methods.insert(Symbol::from("count"), Ty::Int);
    cp_cls.instance_methods.insert(Symbol::from("empty?"), Ty::Bool);
    // `each`, `build`, `create` — return types depend on the target
    // class which isn't known from the proxy type alone. Leave as
    // unknown() placeholders; real resolution requires threading
    // association metadata through the ivar type, which is future
    // work.
    classes.insert(cp_class, cp_cls);

    // `ActiveRecord::AdapterInterface` — the 9-method contract that
    // `runtime/ruby/active_record/base.rb` calls into via
    // `ActiveRecord.adapter.X`. Each per-target runtime ships its
    // own concrete impl (Rust trait + impls in `runtime/rust/`,
    // Crystal abstract class + SqliteAdapter, TS interface +
    // SqliteActiveRecordAdapter). On the
    // Ruby side there's no class declaration — the RBS for
    // `ActiveRecord.adapter` previously returned `untyped`, which
    // let TS get away with `any` but left rust emit producing
    // method calls on `serde_json::Value` (E0599 on
    // `.find/.where/.all/.insert/.update/.delete/.count/.exists/.truncate`).
    // Registering it here gives the body-typer a concrete class to
    // dispatch against; the RBS sidecar then references it as
    // `() -> AdapterInterface`.
    let hash_str_untyped = Ty::Hash {
        key: std::sync::Arc::new(Ty::Str),
        value: std::sync::Arc::new(Ty::Untyped),
    };
    let row_ty = hash_str_untyped.clone();
    let nilable_row = Ty::Union {
        variants: vec![row_ty.clone(), Ty::Nil].into(),
    };
    let array_of_rows = Ty::Array { elem: std::sync::Arc::new(row_ty.clone()) };
    let mut adapter_iface = ClassInfo::default();
    adapter_iface
        .instance_methods
        .insert(Symbol::from("all"), array_of_rows.clone());
    adapter_iface
        .instance_methods
        .insert(Symbol::from("find"), nilable_row.clone());
    adapter_iface
        .instance_methods
        .insert(Symbol::from("where"), array_of_rows.clone());
    adapter_iface
        .instance_methods
        .insert(Symbol::from("count"), Ty::Int);
    adapter_iface
        .instance_methods
        .insert(Symbol::from("exists?"), Ty::Bool);
    adapter_iface
        .instance_methods
        .insert(Symbol::from("insert"), Ty::Int);
    adapter_iface
        .instance_methods
        .insert(Symbol::from("update"), Ty::Nil);
    adapter_iface
        .instance_methods
        .insert(Symbol::from("delete"), Ty::Nil);
    adapter_iface
        .instance_methods
        .insert(Symbol::from("truncate"), Ty::Nil);
    classes.insert(
        ClassId(Symbol::from("ActiveRecord::AdapterInterface")),
        adapter_iface,
    );

    // Active Storage — the value type a `has_one_attached` reader
    // answers, the blob behind it, the identity variant, and the
    // storage-service seam. The analyzer knew NOTHING about Active
    // Storage, so the reader `lower::attached` synthesizes (`def avatar;
    // ActiveStorage::Attached.new(…); end`) had no type to answer with
    // and every `user.avatar` read was a dispatch failure — including
    // the `@bot.avatar` in a partial, which is how it stayed hidden
    // until `@bot` itself started resolving.
    //
    // The method lists are `runtime/ruby/active_storage.rbs` verbatim,
    // so the analyzer and a strict target agree.
    {
        let attached_id = ClassId(Symbol::from("ActiveStorage::Attached"));
        let blob_id = ClassId(Symbol::from("ActiveStorage::Blob"));
        // `Blob#filename` is an `ActiveStorage::Filename` (extension,
        // base, …), not a String — app code that wants the text writes
        // `filename.to_s`, and Action Text's `_blob` partial reads
        // `blob.filename.extension`. `runtime/ruby/active_storage.rb`
        // answers the same class.
        let filename_id = ClassId(Symbol::from("ActiveStorage::Filename"));
        {
            let mut filename = ClassInfo::default();
            for m in [
                "to_s", "extension", "extension_with_delimiter", "extension_without_delimiter",
                "base", "sanitized", "as_json",
            ] {
                filename.instance_methods.insert(Symbol::from(m), Ty::Str);
            }
            filename.instance_methods.insert(Symbol::from("=="), Ty::Bool);
            classes.insert(filename_id.clone(), filename);
        }
        let metadata_id = ClassId(Symbol::from("ActiveStorage::BlobMetadata"));
        let variant_id = ClassId(Symbol::from("ActiveStorage::VariantWithRecord"));
        let service_id = ClassId(Symbol::from("ActiveStorage::Service"));
        let analyzer_id = ClassId(Symbol::from("ActiveStorage::ImageAnalyzer"));
        let class_ty = |id: &ClassId| Ty::Class { id: id.clone(), args: vec![].into() };
        let nilable = |ty: Ty| Ty::Union { variants: vec![ty, Ty::Nil].into() };
        let nilable_str = nilable(Ty::Str);

        let mut attached = ClassInfo::default();
        for (m, ty) in [
            ("attached?", Ty::Bool),
            ("blob", nilable(class_ty(&blob_id))),
            ("filename", nilable(class_ty(&filename_id))),
            ("content_type", nilable_str.clone()),
            ("download", nilable_str.clone()),
            ("key", Ty::Str),
            ("signed_id", Ty::Str),
            ("byte_size", Ty::Int),
            ("metadata", class_ty(&metadata_id)),
            ("video?", Ty::Bool),
            ("image?", Ty::Bool),
            ("audio?", Ty::Bool),
            ("variable?", Ty::Bool),
            ("previewable?", Ty::Bool),
            ("representable?", Ty::Bool),
            ("analyze", Ty::Nil),
            ("variant", class_ty(&variant_id)),
            ("representation", class_ty(&variant_id)),
            ("preview", class_ty(&variant_id)),
            ("url", nilable_str.clone()),
            ("route_url", Ty::Str),
            ("attach_blob", Ty::Nil),
            ("attach", Ty::Nil),
            ("purge", Ty::Nil),
            ("purge_later", Ty::Nil),
            ("destroy", Ty::Nil),
        ] {
            attached.instance_methods.insert(Symbol::from(m), ty);
        }
        attached.instance_methods.insert(
            Symbol::from("variations"),
            Ty::Array { elem: std::sync::Arc::new(class_ty(&ClassId(Symbol::from("ActiveStorage::Variation")))) },
        );
        classes.insert(attached_id.clone(), attached);

        // `has_many_attached` proxy — `attachments` answers
        // `ManyAttachment` (runtime join-row value), not the
        // synthesized Attachment MODEL, so the registry can name it
        // without racing the model loop.
        {
            let many_row_id = ClassId(Symbol::from("ActiveStorage::ManyAttachment"));
            let mut many_row = ClassInfo::default();
            many_row.instance_methods.insert(Symbol::from("id"), Ty::Int);
            many_row.instance_methods.insert(
                Symbol::from("blob"),
                Ty::Union {
                    variants: vec![class_ty(&blob_id), Ty::Nil].into(),
                },
            );
            many_row.instance_methods.insert(
                Symbol::from("filename"),
                Ty::Union {
                    variants: vec![class_ty(&filename_id), Ty::Nil].into(),
                },
            );
            many_row.instance_methods.insert(
                Symbol::from("content_type"),
                Ty::Union {
                    variants: vec![Ty::Str, Ty::Nil].into(),
                },
            );
            many_row.instance_methods.insert(Symbol::from("url"), Ty::Str);
            many_row.instance_methods.insert(Symbol::from("route_url"), Ty::Str);
            many_row.instance_methods.insert(Symbol::from("purge"), Ty::Nil);
            many_row.instance_methods.insert(Symbol::from("purge_later"), Ty::Nil);
            classes.insert(many_row_id.clone(), many_row);

            let many_id = ClassId(Symbol::from("ActiveStorage::AttachedMany"));
            let mut many = ClassInfo::default();
            many.instance_methods.insert(Symbol::from("attached?"), Ty::Bool);
            many.instance_methods.insert(
                Symbol::from("attachments"),
                Ty::Array {
                    elem: std::sync::Arc::new(class_ty(&many_row_id)),
                },
            );
            // `delegate_missing_to :attachments` — `each` is the
            // Enumerable call the corpus makes (`embeds.each(&:filename)`).
            many.instance_methods.insert(
                Symbol::from("each"),
                super::block_fn(
                    &class_ty(&many_row_id),
                    Ty::Array { elem: std::sync::Arc::new(class_ty(&many_row_id)) },
                ),
            );
            // The other Enumerable reads views make of the proxy: a
            // jbuilder block over `record.pictures` maps it, and
            // `size` / `empty?` guard it.
            many.instance_methods.insert(
                Symbol::from("map"),
                super::block_fn(
                    &class_ty(&many_row_id),
                    Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
                ),
            );
            let many_row_arr = Ty::Array {
                elem: std::sync::Arc::new(class_ty(&many_row_id)),
            };
            many.instance_methods.insert(
                Symbol::from("select"),
                super::block_fn(&class_ty(&many_row_id), many_row_arr.clone()),
            );
            many.instance_methods.insert(
                Symbol::from("reject"),
                super::block_fn(&class_ty(&many_row_id), many_row_arr.clone()),
            );
            many.instance_methods.insert(
                Symbol::from("find"),
                super::block_fn(&class_ty(&many_row_id), nilable(class_ty(&many_row_id))),
            );
            many.instance_methods.insert(
                Symbol::from("filter_map"),
                super::block_fn(
                    &class_ty(&many_row_id),
                    Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
                ),
            );
            many.instance_methods.insert(Symbol::from("size"), Ty::Int);
            many.instance_methods.insert(Symbol::from("length"), Ty::Int);
            many.instance_methods.insert(
                Symbol::from("count"),
                super::block_fn(&class_ty(&many_row_id), Ty::Int),
            );
            many.instance_methods.insert(Symbol::from("empty?"), Ty::Bool);
            many.instance_methods.insert(
                Symbol::from("any?"),
                super::block_fn(&class_ty(&many_row_id), Ty::Bool),
            );
            many.instance_methods.insert(Symbol::from("present?"), Ty::Bool);
            many.instance_methods.insert(Symbol::from("blank?"), Ty::Bool);
            many.instance_methods.insert(Symbol::from("loaded?"), Ty::Bool);
            many.instance_methods.insert(Symbol::from("includes"), class_ty(&many_id));
            many.instance_methods.insert(Symbol::from("preload"), class_ty(&many_id));
            many.instance_methods.insert(Symbol::from("to_a"), many_row_arr);
            many.instance_methods.insert(
                Symbol::from("blobs"),
                Ty::Array {
                    elem: std::sync::Arc::new(class_ty(&blob_id)),
                },
            );
            many.instance_methods.insert(Symbol::from("attach_blob"), Ty::Nil);
            many.instance_methods.insert(Symbol::from("attach"), Ty::Nil);
            many.instance_methods.insert(Symbol::from("purge"), Ty::Nil);
            many.instance_methods.insert(Symbol::from("purge_later"), Ty::Nil);
            many.instance_methods.insert(Symbol::from("first"), nilable(class_ty(&many_row_id)));
            many.instance_methods.insert(Symbol::from("last"), nilable(class_ty(&many_row_id)));
            many.instance_methods.insert(Symbol::from("destroy"), Ty::Nil);
            classes.insert(many_id, many);
        }

        let mut blob = ClassInfo::default();
        for (m, ty) in [
            ("id", Ty::Int),
            ("key", Ty::Str),
            ("filename", class_ty(&filename_id)),
            ("content_type", Ty::Str),
            ("byte_size", Ty::Int),
            ("checksum", Ty::Str),
            ("metadata", class_ty(&metadata_id)),
            ("signed_id", Ty::Str),
            ("download", Ty::Str),
            ("purge", Ty::Nil),
            ("purge_later", Ty::Nil),
            // `ActionText::Attachable` — the ruby-family Blob reopen
            // (runtime/spinel/active_storage_disk.rb) mints it.
            ("attachable_sgid", Ty::Str),
            ("video?", Ty::Bool),
            ("image?", Ty::Bool),
            ("audio?", Ty::Bool),
            ("variable?", Ty::Bool),
            ("url", Ty::Str),
            // `lower::attached_url`'s String reader, on every `url` shape.
            ("route_url", Ty::Str),
            // Attachment#url and Attached#route_url call `redirect_url`;
            // register it beside `url` so synthesized helpers type.
            ("redirect_url", Ty::Str),
            // Action Text's `_blob` partial: a previewable or variable
            // blob renders through `representation(transformations)`.
            ("representable?", Ty::Bool),
            ("previewable?", Ty::Bool),
            ("representation", class_ty(&variant_id)),
            ("preview", class_ty(&variant_id)),
            ("variant", class_ty(&variant_id)),
        ] {
            blob.instance_methods.insert(Symbol::from(m), ty);
        }
        for (m, ty) in [
            ("service", class_ty(&service_id)),
            ("find", nilable(class_ty(&blob_id))),
            ("find_by_key", nilable(class_ty(&blob_id))),
            ("find_signed", nilable(class_ty(&blob_id))),
            ("create_and_upload!", class_ty(&blob_id)),
            ("from_attachable", nilable(class_ty(&blob_id))),
            ("from_io_hash", nilable(class_ty(&blob_id))),
            ("generate_key", Ty::Str),
        ] {
            blob.class_methods.insert(Symbol::from(m), ty);
        }
        classes.insert(blob_id.clone(), blob);

        let mut metadata = ClassInfo::default();
        metadata.instance_methods.insert(Symbol::from("[]"), nilable(Ty::Int));
        metadata.instance_methods.insert(Symbol::from("width"), Ty::Int);
        metadata.instance_methods.insert(Symbol::from("height"), Ty::Int);
        metadata.instance_methods.insert(Symbol::from("to_json"), Ty::Str);
        classes.insert(metadata_id, metadata);

        // The variant is Rails' `VariantWithRecord`: `image` is the
        // variant record's own attachment once processed (nil for the
        // identity variant), `blob` the ORIGINAL, `image_blob` the
        // transformed one.
        let variation_id = ClassId(Symbol::from("ActiveStorage::Variation"));
        let mut variant = ClassInfo::default();
        for (m, ty) in [
            ("processed", class_ty(&variant_id)),
            ("processed?", Ty::Bool),
            ("process", Ty::Nil),
            ("image", nilable(class_ty(&attached_id))),
            ("blob", nilable(class_ty(&blob_id))),
            ("image_blob", nilable(class_ty(&blob_id))),
            ("variation", nilable(class_ty(&variation_id))),
            ("key", Ty::Str),
            ("filename", Ty::Str),
            ("url", Ty::Str),
            ("route_url", Ty::Str),
        ] {
            variant.instance_methods.insert(Symbol::from(m), ty);
        }
        variant.class_methods.insert(Symbol::from("record_select"), Ty::Str);
        variant.class_methods.insert(Symbol::from("purge_records_of"), Ty::Nil);
        classes.insert(variant_id, variant);
        let mut variant_record = ClassInfo::default();
        variant_record.class_methods.insert(Symbol::from("count"), Ty::Int);
        classes.insert(ClassId(Symbol::from("ActiveStorage::VariantRecord")), variant_record);

        // One `attachable.variant :name, resize_to_limit: [w, h],
        // format: :f` declaration, constructed into the reader by
        // `lower::attached`.
        let mut variation = ClassInfo::default();
        for (m, ty) in [
            ("name", Ty::Str),
            ("width", Ty::Int),
            ("height", Ty::Int),
            ("format", Ty::Str),
            ("resize?", Ty::Bool),
            ("output_format", Ty::Str),
            ("output_content_type", Ty::Str),
            ("encode", Ty::Str),
            ("digest", Ty::Str),
        ] {
            variation.instance_methods.insert(Symbol::from(m), ty);
        }
        variation.class_methods.insert(Symbol::from("decode"), nilable(class_ty(&variation_id)));
        classes.insert(variation_id, variation);

        // The pixel seam: bytes in, bytes out; raises in the shared
        // runtime, reopened over ruby-vips by the ruby family.
        let mut processor = ClassInfo::default();
        processor.class_methods.insert(Symbol::from("transform"), Ty::Str);
        classes.insert(ClassId(Symbol::from("ActiveStorage::Processor")), processor);

        let mut service = ClassInfo::default();
        service.instance_methods.insert(Symbol::from("path_for"), Ty::Str);
        service.instance_methods.insert(Symbol::from("upload"), Ty::Nil);
        service.instance_methods.insert(Symbol::from("download"), Ty::Str);
        service.instance_methods.insert(Symbol::from("delete"), Ty::Nil);
        service.instance_methods.insert(Symbol::from("exist?"), Ty::Bool);
        classes.insert(service_id, service);

        let mut analyzer = ClassInfo::default();
        analyzer.class_methods.insert(
            Symbol::from("dimensions"),
            Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        );
        classes.insert(analyzer_id, analyzer);

        // `ActiveStorage::Previewer` / nested `VideoPreviewer` — the
        // class-side `poster` is the draw path; the nested class is the
        // constant apps subclass (campfire's `TimeLimitedVideoPreviewer`).
        // Both must resolve so inheritance and `previewers` identity
        // checks type as classes rather than unsupported constants.
        let previewer_id = ClassId(Symbol::from("ActiveStorage::Previewer"));
        let mut previewer = ClassInfo::default();
        previewer.class_methods.insert(Symbol::from("poster"), Ty::Str);
        classes.insert(previewer_id.clone(), previewer);
        let mut video_previewer = ClassInfo::default();
        video_previewer.parent = Some(previewer_id);
        classes.insert(
            ClassId(Symbol::from("ActiveStorage::Previewer::VideoPreviewer")),
            video_previewer,
        );

        // The multipart part a permitted `has_one_attached` field
        // carries (`runtime/spinel/multipart.rbs` verbatim): what the
        // synthesized params class types the field as, and what
        // `Blob.from_attachable` narrows to.
        let mut uploaded = ClassInfo::default();
        uploaded.instance_methods.insert(Symbol::from("original_filename"), Ty::Str);
        uploaded.instance_methods.insert(Symbol::from("content_type"), Ty::Str);
        uploaded.instance_methods.insert(Symbol::from("read"), Ty::Str);
        uploaded.instance_methods.insert(Symbol::from("size"), Ty::Int);
        // The file behind the part, as Rack hands it over: the Tempfile
        // (`params[:file].tempfile`) and its path on disk. The Tempfile
        // is not modelled, so it is a gradual boundary.
        uploaded.instance_methods.insert(Symbol::from("tempfile"), Ty::Untyped);
        uploaded.instance_methods.insert(Symbol::from("path"), Ty::Str);
        uploaded.instance_methods.insert(Symbol::from("to_s"), Ty::Str);
        let uploaded_id = ClassId(Symbol::from("ActionDispatch::Http::UploadedFile"));
        uploaded.class_methods.insert(
            Symbol::from("from_params"),
            nilable(class_ty(&uploaded_id)),
        );
        uploaded.class_methods.insert(Symbol::from("provided"), Ty::Bool);
        uploaded.class_methods.insert(Symbol::from("name_of"), Ty::Str);
        classes.insert(uploaded_id, uploaded);

        let mut storage = ClassInfo::default();
        for m in ["default_variable_content_types", "variable_content_types"] {
            storage.class_methods.insert(Symbol::from(m), Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
        }
        storage.class_methods.insert(Symbol::from("variable_content_type?"), Ty::Bool);
        storage.class_methods.insert(Symbol::from("content_type_for_format"), Ty::Str);
        storage.class_methods.insert(Symbol::from("content_type_for_filename"), Ty::Str);
        storage.class_methods.insert(Symbol::from("url_filename"), Ty::Str);
        classes.insert(ClassId(Symbol::from("ActiveStorage")), storage);

        // `ActiveStorage::Current` — `runtime/ruby/active_storage.rbs`
        // verbatim (url_options / setter / set / base_url).
        let url_options_hash = Ty::Hash {
            key: std::sync::Arc::new(Ty::Sym),
            value: std::sync::Arc::new(Ty::Untyped),
        };
        let nilable_url_options = nilable(url_options_hash);
        let mut current = ClassInfo::default();
        current
            .class_methods
            .insert(Symbol::from("url_options"), nilable_url_options.clone());
        current
            .class_methods
            .insert(Symbol::from("url_options="), nilable_url_options);
        current.class_methods.insert(
            Symbol::from("set"),
            super::block_fn(&Ty::Untyped, Ty::Untyped),
        );
        current.class_methods.insert(Symbol::from("base_url"), Ty::Str);
        classes.insert(ClassId(Symbol::from("ActiveStorage::Current")), current);
    }

    // Arel — the low-level SQL AST that advanced scopes reach for
    // (`Model.arel_table[:col].not_in(subquery)`, `relation.arel.exists`,
    // `Arel.sql(...)`). A small class family whose methods all return
    // Arel nodes (never `Untyped`), so a chain that drops into Arel
    // stays typed instead of collapsing to a gradual escape at the
    // first `arel_table`/`arel`/`Arel.sql` hop. Precision is coarse —
    // every predicate/combinator returns the same `Arel::Node`; the
    // win is that the chain resolves rather than which node it is.
    let arel_node = Ty::Class { id: ClassId(Symbol::from("Arel::Node")), args: vec![].into() };
    let arel_attribute_ty =
        Ty::Class { id: ClassId(Symbol::from("Arel::Attribute")), args: vec![].into() };
    let arel_select_mgr =
        Ty::Class { id: ClassId(Symbol::from("Arel::SelectManager")), args: vec![].into() };

    // `Arel.sql(...)` / `Arel.star` — module-level node constructors.
    // `sql` answers the literal it built (`Arel::Nodes::SqlLiteral`),
    // which is the node `to_s` renders back to the fragment.
    let sql_literal = Ty::Class { id: ClassId(Symbol::from("Arel::Nodes::SqlLiteral")), args: vec![].into() };
    let mut arel_mod = ClassInfo::default();
    arel_mod.class_methods.insert(Symbol::from("sql"), sql_literal.clone());
    arel_mod.class_methods.insert(Symbol::from("star"), arel_node.clone());
    classes.insert(ClassId(Symbol::from("Arel")), arel_mod);

    let quoted = Ty::Class { id: ClassId(Symbol::from("Arel::Nodes::Quoted")), args: vec![].into() };
    let case_node = Ty::Class { id: ClassId(Symbol::from("Arel::Nodes::Case")), args: vec![].into() };
    let pred_and_alias: Vec<(&str, Ty)> = vec![
        ("eq", arel_node.clone()),
        ("not_eq", arel_node.clone()),
        ("gt", arel_node.clone()),
        ("gteq", arel_node.clone()),
        ("lt", arel_node.clone()),
        ("lteq", arel_node.clone()),
        ("in", arel_node.clone()),
        ("not_in", arel_node.clone()),
        ("matches", arel_node.clone()),
        ("as", sql_literal.clone()),
        ("to_s", Ty::Str),
        ("to_sql", Ty::Str),
    ];
    let mut sql_lit_methods = pred_and_alias.clone();
    for agg in ["count", "sum", "minimum", "maximum", "average"] {
        sql_lit_methods.push((agg, arel_node.clone()));
    }
    register_node(classes, "Arel::Nodes", &[("build_quoted", quoted.clone())], &[]);
    register_node(classes, "Arel::Nodes::Node", &[], &pred_and_alias);
    register_node(classes, "Arel::Nodes::SqlLiteral", &[], &sql_lit_methods);
    register_node(classes, "Arel::Nodes::Quoted", &[], &[("to_s", Ty::Str), ("to_sql", Ty::Str)]);
    register_node(classes, "Arel::Nodes::Not", &[], &[("to_s", Ty::Str), ("to_sql", Ty::Str)]);
    register_node(classes, "Arel::Nodes::NamedFunction", &[], &pred_and_alias);
    // An ordering's `expr` is what it sorts by: the column's attribute
    // for a term `relation.order_values` builds from a Symbol or Hash,
    // or the SQL literal an app ordering wraps
    // (`Arel::Nodes::Ascending.new(Arel.sql("LOWER(title)"))`), kept as
    // given as Rails' Arel::Nodes::Unary keeps it. `name` still reads on
    // the attribute arm.
    let ordering_expr = Ty::Union { variants: vec![arel_attribute_ty.clone(), sql_literal.clone()].into() };
    for order in ["Arel::Nodes::Ordering", "Arel::Nodes::Ascending", "Arel::Nodes::Descending"] {
        let node = Ty::Class { id: ClassId(Symbol::from(order)), args: vec![].into() };
        register_node(
            classes,
            order,
            &[],
            &[
                ("expr", ordering_expr.clone()),
                ("nulls_first", node.clone()),
                ("nulls_last", node),
                ("to_s", Ty::Str),
                ("to_sql", Ty::Str),
            ],
        );
    }
    let mut predicate_methods = pred_and_alias.clone();
    for comb in ["and", "or", "not"] {
        predicate_methods.push((comb, arel_node.clone()));
    }
    register_node(classes, "Arel::Nodes::Predicate", &[], &predicate_methods);
    let mut grouping_methods = pred_and_alias.clone();
    grouping_methods.push(("expr", Ty::Untyped));
    register_node(classes, "Arel::Nodes::Grouping", &[], &grouping_methods);
    let mut case_methods = pred_and_alias;
    case_methods.push(("when", case_node.clone()));
    case_methods.push(("then", case_node.clone()));
    case_methods.push(("else", case_node));
    register_node(classes, "Arel::Nodes::Case", &[], &case_methods);

    // `Model.arel_table` → table; `table[:col]` → attribute. A table
    // also delegates query-builder calls to a select manager
    // (`table.project(Arel.star)`, `table.where(...)`).
    let mut arel_table = ClassInfo::default();
    arel_table.instance_methods.insert(Symbol::from("[]"), arel_attribute_ty.clone());
    for m in [
        "project", "where", "order", "group", "having", "join", "on",
        "take", "skip", "from", "distinct",
    ] {
        arel_table.instance_methods.insert(Symbol::from(m), arel_select_mgr.clone());
    }
    classes.insert(ClassId(Symbol::from("Arel::Table")), arel_table);

    // `Arel::Attribute` predicates → node.
    let mut arel_attribute = ClassInfo::default();
    for pred in [
        "eq", "not_eq", "in", "not_in", "gt", "gteq", "lt", "lteq",
        "matches", "does_not_match", "between", "eq_any", "in_any",
        "asc", "desc", "count", "sum", "minimum", "maximum", "average", "as",
    ] {
        arel_attribute.instance_methods.insert(Symbol::from(pred), arel_node.clone());
    }
    arel_attribute.instance_methods.insert(Symbol::from("name"), Ty::Str);
    arel_attribute.instance_methods.insert(Symbol::from("to_s"), Ty::Str);
    arel_attribute.instance_methods.insert(Symbol::from("to_sql"), Ty::Str);
    classes.insert(ClassId(Symbol::from("Arel::Attribute")), arel_attribute);

    // `Arel::Node` boolean combinators, predicates, and aggregates chain into nodes;
    // `where(node)` already accepts any argument type.
    let mut arel_node_cls = ClassInfo::default();
    for m in [
        "and", "or", "not",
        "eq", "not_eq", "gt", "gteq", "lt", "lteq", "in", "not_in", "matches",
        "count", "sum", "minimum", "maximum", "average", "as",
    ] {
        arel_node_cls.instance_methods.insert(Symbol::from(m), arel_node.clone());
    }
    arel_node_cls.instance_methods.insert(Symbol::from("to_s"), Ty::Str);
    arel_node_cls.instance_methods.insert(Symbol::from("to_sql"), Ty::Str);
    classes.insert(ClassId(Symbol::from("Arel::Node")), arel_node_cls);

    // `relation.arel` / `Model.arel` → select manager; `.exists` / `.as` →
    // node; further builder calls stay on the manager.
    let mut arel_select = ClassInfo::default();
    arel_select.instance_methods.insert(Symbol::from("exists"), arel_node.clone());
    arel_select.instance_methods.insert(Symbol::from("as"), sql_literal);
    arel_select.instance_methods.insert(Symbol::from("to_s"), Ty::Str);
    arel_select.instance_methods.insert(Symbol::from("to_sql"), Ty::Str);
    for m in ["where", "project", "join", "on", "group", "order", "take", "skip"] {
        arel_select.instance_methods.insert(Symbol::from(m), arel_select_mgr.clone());
    }
    classes.insert(ClassId(Symbol::from("Arel::SelectManager")), arel_select);
}

fn register_node(
    classes: &mut HashMap<ClassId, ClassInfo>,
    name: &str,
    class_methods: &[(&str, Ty)],
    instance_methods: &[(&str, Ty)],
) {
    let mut info = ClassInfo::default();
    for (method, ty) in class_methods {
        info.class_methods.insert(Symbol::from(*method), ty.clone());
    }
    for (method, ty) in instance_methods {
        info.instance_methods.insert(Symbol::from(*method), ty.clone());
    }
    classes.insert(ClassId(Symbol::from(name)), info);
}

/// Action Text's VALUE surface — `ActionText::Content` (the coder a
/// `has_rich_text` attribute reads back through) and
/// `ActionText::Attachment` (one parsed `<action-text-attachment>`
/// node). Both are implemented in `runtime/ruby/action_text.rb`; this
/// registration is what lets an app call `message.body.to_plain_text`
/// and have it type.
///
/// `ActionText::RichText` is deliberately absent: it has a table, so
/// `lower::rich_text` synthesizes it as an ordinary Model and it
/// registers through the model loop like every other. Registering a
/// stand-in here would shadow the real one.
///
/// Unconditional, like every other entry in this file — an app with no
/// `has_rich_text` simply never dispatches against these.
/// `ActionCable.server` and the two hops campfire takes off it —
/// `.remote_connections.where(current_user:).disconnect(reconnect:)`,
/// which `User#close_remote_connections` writes. Every class here
/// exists in `runtime/spinel/action_cable.rb`; the registry is the only
/// place they did not, so a call the emitted tree resolves read out as
/// `no known method server on Class { ActionCable }`.
///
/// `broadcast` is on the same singleton and answers nothing, which is
/// what the runtime returns.
pub(in crate::analyze) fn register_action_cable(classes: &mut HashMap<ClassId, ClassInfo>) {
    let server_id = ClassId(Symbol::from("ActionCable::Server"));
    let remotes_id = ClassId(Symbol::from("ActionCable::RemoteConnections"));
    let remote_id = ClassId(Symbol::from("ActionCable::RemoteConnection"));

    let mut remote = ClassInfo::default();
    remote.instance_methods.insert(Symbol::from("disconnect"), Ty::Nil);
    classes.insert(remote_id.clone(), remote);

    let mut remotes = ClassInfo::default();
    remotes
        .instance_methods
        .insert(Symbol::from("where"), Ty::Class { id: remote_id, args: vec![].into() });
    classes.insert(remotes_id.clone(), remotes);

    // `server.config.mount_path`, which `lower::config_reader` folds to its literal; no other reader is.
    let config_id = ClassId(Symbol::from("ActionCable::Server::Configuration"));
    let mut config = ClassInfo::default();
    config.instance_methods.insert(Symbol::from("mount_path"), Ty::Str);
    classes.insert(config_id.clone(), config);

    let mut server = ClassInfo::default();
    server.instance_methods.insert(Symbol::from("config"), Ty::Class { id: config_id, args: vec![].into() });
    server.instance_methods.insert(Symbol::from("broadcast"), Ty::Nil);
    server
        .instance_methods
        .insert(Symbol::from("remote_connections"), Ty::Class { id: remotes_id, args: vec![].into() });
    classes.insert(server_id.clone(), server);

    let mut cable = ClassInfo::default();
    cable
        .class_methods
        .insert(Symbol::from("server"), Ty::Class { id: server_id, args: vec![].into() });
    // `ActionCable::INTERNAL`, as both cable runtimes define it: the
    // `message_types` and `disconnect_reasons` tables, each a table of
    // Strings (campfire's `close reason:
    // ActionCable::INTERNAL[:disconnect_reasons][:unauthorized]`).
    let strings = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Str) };
    cable.constants.insert(
        Symbol::from("INTERNAL"),
        Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(strings) },
    );
    classes.insert(ClassId(Symbol::from("ActionCable")), cable);
}

/// `Sentry` as `runtime/ruby/gem_facades.rbs` declares it: the gem on
/// the CRuby tree, the façade on the others. Registered only when the
/// app locks `sentry-ruby`; without it Rails has no `Sentry` either.
pub(in crate::analyze) fn register_sentry(classes: &mut HashMap<ClassId, ClassInfo>) {
    let mut sentry = ClassInfo::default();
    for m in ["capture_exception", "capture_message"] {
        sentry.class_methods.insert(Symbol::from(m), Ty::Nil);
    }
    classes.insert(ClassId(Symbol::from("Sentry")), sentry);
}

pub(in crate::analyze) fn register_action_text(classes: &mut HashMap<ClassId, ClassInfo>) {
    let attachment_id = ClassId(Symbol::from("ActionText::Attachment"));
    let attachment_ty = Ty::Class { id: attachment_id.clone(), args: vec![].into() };

    let mut attachment = ClassInfo::default();
    for m in ["sgid", "content_type", "url", "to_plain_text", "to_html", "to_s", "[]"] {
        attachment.instance_methods.insert(Symbol::from(m), Ty::Str);
    }
    // `filename` is the blob's `ActiveStorage::Filename` (Rails
    // delegates it; the runtime wraps the node's text the same way).
    attachment.instance_methods.insert(
        Symbol::from("filename"),
        Ty::Class { id: ClassId(Symbol::from("ActiveStorage::Filename")), args: vec![].into() },
    );
    // `node_attributes["caption"].presence` — the caption typed in the
    // editor, stored on the `<action-text-attachment>` node; nil when
    // there is none.
    attachment.instance_methods.insert(
        Symbol::from("caption"),
        Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
    );
    for m in ["node_attributes", "full_attributes"] {
        attachment.instance_methods.insert(
            Symbol::from(m),
            Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) },
        );
    }
    // `delegate_missing_to :attachable`: an attachment wrapping a blob
    // answers everything the blob does (`representable?`, `filename`,
    // `byte_size`), which is how Action Text's `_blob` partial reads
    // its `blob` local — an Attachment, not a Blob — as if it were one.
    // The parent walk is that delegation for the Blob attachable.
    attachment.parent = Some(ClassId(Symbol::from("ActiveStorage::Blob")));
    attachment.instance_methods.insert(
        Symbol::from("attributes"),
        Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) },
    );
    // Read as a constant by content filters (`Attachment.tag_name`),
    // which is why it is a class method and not a bare literal.
    attachment.class_methods.insert(Symbol::from("tag_name"), Ty::Str);
    // `Attachment.from_node(node)` — how a test builds one from markup
    // it wrote (`Fragment.wrap(html).find_all(tag).first`); typed so a
    // local holding it is KNOWN to be an Attachment, which is what
    // `lower::controller_class_render` needs to send
    // `render partial: attachment.to_partial_path` to the attachment's
    // own per-app dispatch.
    attachment.class_methods.insert(Symbol::from("from_node"), attachment_ty.clone());
    attachment.instance_methods.insert(Symbol::from("to_partial_path"), Ty::Str);
    // What the node names: a record, a blob or a content attachable, as `runtime/ruby/action_text.rb` builds it.
    attachment.instance_methods.insert(Symbol::from("attachable"), Ty::Untyped);
    classes.insert(attachment_id, attachment);

    // `ActionText::Fragment` / `ActionText::Node` — the element view a
    // content filter (and a test) reads markup through: the selector
    // scans answer nodes, a node answers its attributes and its html.
    let fragment_id = ClassId(Symbol::from("ActionText::Fragment"));
    let fragment_ty = Ty::Class { id: fragment_id.clone(), args: vec![].into() };
    let node_id = ClassId(Symbol::from("ActionText::Node"));
    let node_ty = Ty::Class { id: node_id.clone(), args: vec![].into() };
    let mut fragment = ClassInfo::default();
    fragment.class_methods.insert(Symbol::from("wrap"), fragment_ty.clone());
    for m in ["to_s", "to_html", "source", "to_plain_text"] {
        fragment.instance_methods.insert(Symbol::from(m), Ty::Str);
    }
    for m in ["find_all", "css"] {
        fragment
            .instance_methods
            .insert(Symbol::from(m), Ty::Array { elem: std::sync::Arc::new(node_ty.clone()) });
    }
    fragment.instance_methods.insert(
        Symbol::from("at_css"),
        Ty::Union { variants: vec![node_ty.clone(), Ty::Nil].into() },
    );
    for m in ["replace", "update"] {
        fragment.instance_methods.insert(Symbol::from(m), fragment_ty.clone());
    }
    classes.insert(fragment_id, fragment);
    let mut node = ClassInfo::default();
    for m in ["name", "to_s", "to_html", "inner_html"] {
        node.instance_methods.insert(Symbol::from(m), Ty::Str);
    }
    node.instance_methods
        .insert(Symbol::from("[]"), Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
    node.instance_methods.insert(
        Symbol::from("attributes"),
        Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) },
    );
    classes.insert(node_id, node);

    let mut content = ClassInfo::default();
    for m in ["to_html", "to_s", "as_json", "to_plain_text"] {
        content.instance_methods.insert(Symbol::from(m), Ty::Str);
    }
    for m in ["blank?", "empty?", "present?"] {
        content.instance_methods.insert(Symbol::from(m), Ty::Bool);
    }
    // The element view the runtime's `Content#fragment` builds
    // (campfire's `Message#plain_text_body` asks it for attachments).
    content.instance_methods.insert(Symbol::from("fragment"), fragment_ty.clone());
    content
        .instance_methods
        .insert(Symbol::from("links"), Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    content
        .instance_methods
        .insert(Symbol::from("attachments"), Ty::Array { elem: std::sync::Arc::new(attachment_ty) });
    // DIVERGENCE, and typed as such: Rails resolves each attachment's
    // signed GlobalID back to the record it points at, so this is
    // `Array[ActionText::Attachable]` there. Nothing dereferences an
    // sgid here yet, so the runtime returns an empty list and the
    // element type is gradual rather than a lie about which model
    // comes back.
    content
        .instance_methods
        .insert(Symbol::from("attachables"), Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
    classes.insert(ClassId(Symbol::from("ActionText::Content")), content);
}
