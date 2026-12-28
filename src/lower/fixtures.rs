//! Target-neutral fixture-loading lowering.
//!
//! Resolves every YAML fixture record into a structured plan:
//! which class it becomes, which columns receive literals, and which
//! columns are foreign-key references to another fixture's eventual
//! AUTOINCREMENT rowid. Per-target emitters consume the plan to
//! render `_load_all()` bodies + labeled getters in their own syntax.
//!
//! The lowering does NOT embed any persistence or runtime surface —
//! it only describes *what* goes into each INSERT, not *how* the
//! target wraps it. The Rust emitter wraps it in `article.save()`
//! plus a thread-local id map; Python might use sqlite3 directly;
//! Crystal might emit DB.exec. That's per-target.

use super::clock_columns;
use crate::dialect::{Association, Fixture, FixtureFileBlob, FixtureValue, Model};
use crate::expr::Expr;
use crate::ident::{ClassId, Symbol};
use crate::schema::ColumnType;
use crate::ty::Ty;
use crate::App;

/// Every fixture in an app, in declaration order. Emitters render
/// this once as a flat loader that runs at test setup; cross-fixture
/// FK references resolve through runtime lookup keyed on
/// `(target_fixture, target_label)`.
#[derive(Clone, Debug, PartialEq)]
pub struct LoweredFixtureSet {
    pub fixtures: Vec<LoweredFixture>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoweredFixture {
    /// The YAML filename stem: `articles.yml` → `"articles"`.
    pub name: Symbol,
    /// The model class these records hydrate into: `Article`.
    pub class: ClassId,
    /// Records in declaration order.
    pub records: Vec<LoweredFixtureRecord>,
    /// Statements from the file's `<% … %>` ERB tags, to run once
    /// ahead of the inserts and in the same scope as the values.
    /// Empty for every fixture without ERB.
    pub preamble: Vec<Expr>,
    /// Rows rendered by `ActiveStorage::FixtureSet.blob` (see
    /// [`crate::dialect::Fixture::file_blobs`]): label → the call's
    /// arguments. Their records carry no fields; the loader reads,
    /// uploads and inserts the file instead.
    pub file_blobs: indexmap::IndexMap<Symbol, FixtureFileBlob>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoweredFixtureRecord {
    pub label: Symbol,
    pub fields: Vec<LoweredFixtureField>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoweredFixtureField {
    pub column: Symbol,
    pub value: LoweredFixtureValue,
}

/// How to source a column's value at test-setup time.
#[derive(Clone, Debug, PartialEq)]
pub enum LoweredFixtureValue {
    /// Literal scalar from the YAML, typed by the column's schema. The
    /// `raw` field is the YAML string form; emitters apply
    /// target-specific literal syntax (Rust `"foo".to_string()`,
    /// Python `"foo"`, etc.).
    Literal { ty: Ty, raw: String },
    /// `article: one` in `comments.yml` — a reference to another
    /// fixture's label. Resolves to that fixture's AUTOINCREMENT id
    /// at runtime, because id assignment only happens after the
    /// referenced record INSERTs.
    FkLookup {
        target_fixture: Symbol,
        target_label: Symbol,
    },
    /// A `<%= … %>` tag's Ruby, as an expression. Unlike `Literal`
    /// there is no `raw` to re-render per target: the value only
    /// exists once the expression runs, so a target can carry it only
    /// if it can execute Ruby-shaped IR. Ruby-family emitters splice
    /// the expression into the loader body; the others skip the field
    /// and say so in the generated source.
    Ruby(Expr),
}

pub fn lower_fixtures(app: &App) -> LoweredFixtureSet {
    let fixtures = app
        .fixtures
        .iter()
        .map(|f| lower_fixture(f, app))
        .collect();
    LoweredFixtureSet { fixtures }
}

/// Walk `app.library_classes`'s inheritance chain from an STI subclass (e.g.
/// `Employee < Person`, which ingestion keeps in `library_classes` rather than
/// `models`) to its concrete base `Model` for column/association lookup.
pub(crate) fn resolve_sti_base_model<'a>(class: &ClassId, app: &'a App) -> Option<&'a Model> {
    let mut current = class.0.as_str().trim_start_matches("::").to_string();
    let mut seen = crate::det::HashSet::default();
    while seen.insert(current.clone()) {
        let lc = app
            .library_classes
            .iter()
            .find(|c| c.name.0.as_str().trim_start_matches("::") == current && c.parent.is_some())?;
        let raw_parent = lc.parent.as_ref()?.0.as_str().trim_start_matches("::");
        let mut candidates = Vec::new();
        let mut scope = current.as_str();
        while let Some((ns, _)) = scope.rsplit_once("::") {
            candidates.push(format!("{ns}::{raw_parent}"));
            scope = ns;
        }
        candidates.push(raw_parent.to_string());
        for cand in &candidates {
            if let Some(model) = app
                .models
                .iter()
                .find(|m| m.name.0.as_str().trim_start_matches("::") == cand)
            {
                return (!super::model_to_library::markers::is_abstract_class(model)).then_some(model);
            }
        }
        let next = candidates.into_iter().find(|cand| {
            app.library_classes
                .iter()
                .any(|c| c.name.0.as_str().trim_start_matches("::") == cand && c.parent.is_some())
        })?;
        current = next;
    }
    None
}

/// Resolve a fixture's backing model, resolving STI subclasses to their base
/// model while retaining explicit class identity, and falling back to a unique
/// non-abstract model declaring `table_name = <fixture.name>` when no explicit
/// `model_class` is set (e.g. `test/fixtures/profiles.yml` for `Admin::Profile`
/// with `self.table_name = "profiles"`).
fn resolve_fixture_model<'a>(fixture: &Fixture, app: &'a App) -> (ClassId, Option<&'a Model>) {
    // From the PATH, not the flattened name: a fixture in a
    // subdirectory is namespaced (`push/subscriptions` ->
    // `Push::Subscription`), and `singularize_camelize` over the
    // flattened `push_subscriptions` names `PushSubscription` — a class
    // no model registers, so `model` below comes back `None` and every
    // field is dropped as "not a known column".
    let class = fixture.class_id();
    let class_norm = class.0.as_str().trim_start_matches("::");
    if let Some(model) = app
        .models
        .iter()
        .find(|m| m.name.0.as_str().trim_start_matches("::") == class_norm)
    {
        return (model.name.clone(), Some(model));
    }
    if let Some(base_model) = resolve_sti_base_model(&class, app) {
        return (class, Some(base_model));
    }
    if fixture.model_class.is_none() {
        let mut matches = app.models.iter().filter(|m| {
            !super::model_to_library::markers::is_abstract_class(m) && m.table.0 == fixture.name
        });
        if let (Some(model), None) = (matches.next(), matches.next()) {
            return (model.name.clone(), Some(model));
        }
    }
    (class, None)
}

fn lower_fixture(fixture: &Fixture, app: &App) -> LoweredFixture {
    let (class, model) = resolve_fixture_model(fixture, app);

    let records = fixture
        .records
        .iter()
        .map(|(label, raw_fields)| LoweredFixtureRecord {
            label: label.clone(),
            fields: raw_fields
                .iter()
                .flat_map(|(k, v)| resolve_field(k, v, model, app))
                .collect(),
        })
        .collect();

    LoweredFixture {
        name: fixture.name.clone(),
        class,
        records,
        preamble: fixture.preamble.clone(),
        file_blobs: fixture.file_blobs.clone(),
    }
}

/// Resolve one raw (key, value) entry into the lowered field(s) it
/// names. EMPTY when the key doesn't match a known column or
/// association — caller silently drops such entries today, mirroring
/// railcar's tolerance for scaffolding-only columns.
///
/// A Vec rather than an Option because one key can name TWO columns: a
/// POLYMORPHIC reference (`record: first (Message)`) writes both the id
/// and the type, and writing only one of them is worse than writing
/// neither — a row keyed to the right id under no type belongs to
/// every model at once.
fn resolve_field(
    key: &Symbol,
    value: &FixtureValue,
    model: Option<&Model>,
    app: &App,
) -> Vec<LoweredFixtureField> {
    resolve_field_inner(key, value, model, app).unwrap_or_default()
}

fn resolve_field_inner(
    key: &Symbol,
    value: &FixtureValue,
    model: Option<&Model>,
    app: &App,
) -> Option<Vec<LoweredFixtureField>> {
    let model = model?;

    let col_type = app.schema.tables.get(&model.table.0).and_then(|t| t.columns.iter().find(|c| c.name == *key)).map(|c| &c.col_type);
    let clock = matches!(col_type, Some(ColumnType::Time | ColumnType::Clock));
    if clock && let Some(raw) = value.as_scalar().and_then(clock_columns::stored_text) {
        return Some(vec![LoweredFixtureField { column: key.clone(), value: LoweredFixtureValue::Literal { ty: Ty::Str, raw } }]);
    }
    if matches!(col_type, Some(ColumnType::Clock)) {
        let written = match value {
            FixtureValue::Scalar(raw) => super::model_to_library::lit_str(raw.clone()),
            // Not its `inspect`: Rails' YAML reads the quotes off the text again.
            FixtureValue::Ruby(expr) => match &*expr.node {
                crate::expr::ExprNode::Send { recv: Some(value), method, args, block: None, .. } if method.as_str() == "inspect" && args.is_empty() => value.clone(),
                _ => expr.clone(),
            },
        };
        return Some(vec![LoweredFixtureField { column: key.clone(), value: LoweredFixtureValue::Ruby(clock_columns::fixture_text(written)) }]);
    }
    if let Some(ty) = model.attributes.fields.get(key) {
        return Some(vec![LoweredFixtureField {
            column: key.clone(),
            value: match value {
                FixtureValue::Scalar(raw) => {
                    // An `enum` column's fixture value is the LABEL —
                    // campfire's `users.yml` says `role: administrator`
                    // where the column stores `1`. Rails maps it when it
                    // loads the fixture; the mapping is on the model, so
                    // map it here rather than writing the label text into
                    // an integer column. Without this David loaded with
                    // `role = "administrator"` and `david.administrator?`
                    // — which compares against `1` — answered false, so
                    // every test that signs in as an admin failed its
                    // first assertion.
                    if let Some(array) = stored_array_value(model, key, raw, ty, app) {
                        return Some(vec![LoweredFixtureField { column: key.clone(), value: LoweredFixtureValue::Ruby(array) }]);
                    }
                    let (ty, raw) = enum_stored_value(model, key, raw)
                        .unwrap_or_else(|| (ty.clone(), raw.clone()));
                    LoweredFixtureValue::Literal { ty, raw }
                }
                FixtureValue::Ruby(expr) => {
                    LoweredFixtureValue::Ruby(erb_value_for_column(expr, ty))
                }
            },
        }]);
    }

    // Only a scalar can name another fixture's label — `creator: <%=
    // … %>` would be an id-producing expression, and that lands on the
    // column branch above (or nowhere) rather than here.
    let Some(value) = value.as_scalar() else {
        return None;
    };
    // A label may be written as a YAML SYMBOL — campfire's rooms.yml
    // says `creator: :david` where its messages.yml says `creator:
    // david`. Both name the same fixture; Rails resolves the reference
    // by name and a Symbol scalar stringifies to it. Strip the sigil
    // for the lookup ONLY — the column branch above keeps its raw
    // scalar, so a genuine String column whose value starts with `:`
    // is untouched.
    //
    // Silently dropping the field is what makes this expensive: `Room`
    // validates its `creator` present, the generated loader calls
    // `save` and not `save!`, so all seven rooms vanished without a
    // word — and every messages row referencing one went with them.
    let value = value.strip_prefix(':').unwrap_or(value);

    // `blob: handbook_reading_image_blob` in active_storage/attachments.yml.
    // Rails resolves it through the Attachment's `belongs_to :blob`; the
    // synthesized Attachment model leaves that association out (the blob
    // is a runtime class, see `lower::attachment_model`), so the
    // reference is resolved here, against the blobs fixture set.
    if crate::lower::attachment_model::is_attachment_model(model) && key.as_str() == "blob" {
        let referenced = app.fixtures.iter().any(|f| {
            f.class_id().0.as_str() == "ActiveStorage::Blob"
                && f.name.as_str() == "active_storage_blobs"
                && f.records.keys().any(|l| l.as_str() == value)
        });
        if referenced && model.attributes.fields.contains_key(&Symbol::from("blob_id")) {
            return Some(vec![LoweredFixtureField {
                column: Symbol::from("blob_id"),
                value: LoweredFixtureValue::FkLookup {
                    target_fixture: Symbol::from("active_storage_blobs"),
                    target_label: Symbol::from(value),
                },
            }]);
        }
    }

    for assoc in model.associations() {
        if let Association::BelongsTo {
            name,
            target,
            foreign_key,
            polymorphic,
            foreign_type,
            ..
        } = assoc
        {
            // Not left out for a label no fixture has: NOT NULL would refuse the row before Rails' foreign key check does.
            let starts_nil = app
                .schema
                .tables
                .get(&model.table.0)
                .is_some_and(|t| t.columns.iter().any(|c| c.name == *foreign_key && c.nil_until_saved));
            // A POLYMORPHIC reference names its class inline, which is
            // how Rails' fixtures spell the two columns as one key:
            //
            //   record: first (Message)   ->  record_id, record_type
            //
            // The declared `target` is meaningless here (the synthesizer
            // parks a placeholder), so the class comes from the value.
            if *polymorphic && name == key {
                let Some((label, class)) = split_polymorphic_reference(value) else {
                    continue;
                };
                let target_value = match fixture_name_for_target(class.as_str(), app) {
                    Some(target_fixture) => {
                        let known = app
                            .fixtures
                            .iter()
                            .find(|f| f.name == target_fixture)
                            .map(|f| f.records.keys().any(|l| l.as_str() == label))
                            .unwrap_or(false);
                        if !known && !starts_nil {
                            continue;
                        }
                        LoweredFixtureValue::FkLookup {
                            target_fixture,
                            target_label: Symbol::from(label.as_str()),
                        }
                    }
                    None if starts_nil => LoweredFixtureValue::Literal {
                        ty: Ty::Int,
                        raw: "0".to_string(),
                    },
                    None => continue,
                };
                return Some(vec![
                    LoweredFixtureField {
                        column: foreign_key.clone(),
                        value: target_value,
                    },
                    LoweredFixtureField {
                        column: foreign_type.clone().unwrap_or_else(|| Symbol::from(format!("{}_type", name.as_str()))),
                        value: LoweredFixtureValue::Literal {
                            ty: Ty::Str,
                            raw: class,
                        },
                    },
                ]);
            }
            if name == key {
                match fixture_name_for_target(target.0.as_str(), app) {
                    Some(target_fixture) => {
                        let target_label = Symbol::from(value);
                        let referenced = app
                            .fixtures
                            .iter()
                            .find(|f| f.name == target_fixture);
                        if starts_nil
                            || referenced
                                .map(|f| f.records.keys().any(|l| l.as_str() == value))
                                .unwrap_or(false)
                        {
                            return Some(vec![LoweredFixtureField {
                                column: foreign_key.clone(),
                                value: LoweredFixtureValue::FkLookup {
                                    target_fixture,
                                    target_label,
                                },
                            }]);
                        }
                    }
                    None if starts_nil => {
                        return Some(vec![LoweredFixtureField {
                            column: foreign_key.clone(),
                            value: LoweredFixtureValue::Literal {
                                ty: Ty::Int,
                                raw: "0".to_string(),
                            },
                        }]);
                    }
                    None => {}
                }
            }
        }
    }
    None
}

/// Resolve the fixture set name for a `belongs_to` target model class.
///
/// Prefers the conventional pluralized snake-case fixture name when present
/// (unless it declares a conflicting explicit `model_class`), then a fixture
/// whose explicit `model_class` (from `_fixture: model_class:` or
/// `set_fixture_class`) or resolved `class_id()` matches `target_class`, then
/// a fixture whose name matches the target model's declared `table_name` (e.g.
/// `Admin::Profile` backed by `profiles` and `test/fixtures/profiles.yml`).
///
/// Returns `None` when no fixture resolves to `target_class` and the
/// conventional fallback fixture exists with a conflicting explicit
/// `model_class`, so callers never emit an `FkLookup` into another class's
/// fixture set.
fn fixture_name_for_target(target_class: &str, app: &App) -> Option<Symbol> {
    let normalized = target_class.trim_start_matches("::");
    let fallback = crate::naming::pluralize_snake(normalized).replace("::", "_");
    if app.fixtures.iter().any(|f| {
        f.name.as_str() == fallback
            && f.model_class
                .as_ref()
                .is_none_or(|mc| mc.as_str().trim_start_matches("::") == normalized)
    }) {
        return Some(Symbol::from(fallback.as_str()));
    }
    if let Some(f) = app.fixtures.iter().find(|f| {
        f.model_class
            .as_ref()
            .is_some_and(|mc| mc.as_str().trim_start_matches("::") == normalized)
    }) {
        return Some(f.name.clone());
    }
    if let Some(f) = app
        .fixtures
        .iter()
        .find(|f| f.class_id().0.as_str().trim_start_matches("::") == normalized)
    {
        return Some(f.name.clone());
    }
    if let Some(f) = app
        .fixtures
        .iter()
        .find(|f| resolve_fixture_model(f, app).0.0.as_str().trim_start_matches("::") == normalized)
    {
        return Some(f.name.clone());
    }
    if app.fixtures.iter().any(|f| {
        f.name.as_str() == fallback
            && resolve_fixture_model(f, app)
                .1
                .is_none_or(|m| m.name.0.as_str().trim_start_matches("::") != normalized)
    }) {
        return None;
    }
    Some(Symbol::from(fallback.as_str()))
}

/// `first (Message)` -> `("first", "Message")`. Rails' own spelling for
/// a polymorphic fixture reference, and the only one it accepts —
/// anything else (a bare label, a Ruby expression) is not a reference
/// this can resolve, because the type column has nowhere to come from.
fn split_polymorphic_reference(scalar: &str) -> Option<(String, String)> {
    let (label, rest) = scalar.split_once(" (")?;
    let class = rest.strip_suffix(')')?;
    if label.is_empty() || class.is_empty() {
        return None;
    }
    Some((label.trim().to_string(), class.trim().to_string()))
}

/// The value an enum column actually stores for `raw`, when `raw` names
/// one of that column's labels. `None` for a non-enum column or a value
/// that is not a label (a column whose enum maps `"active" => "active"`
/// stores the label itself, and this answers that too — harmlessly).
///
/// Reads the same `Model::enums` table `lower::enum_symbols` uses for
/// hand-written `where(role: :bot)`; the two are the query side and the
/// fixture side of one fact.
/// Whether a column stores text. A NULLable column arrives as
/// `Union { variants: [Str, Nil] }`, not `Str` — and campfire's
/// `password_digest` is exactly that, so a bare `matches!(ty, Ty::Str)`
/// matched none of the four fields this rule exists for.
fn is_string_column(ty: &Ty) -> bool {
    match ty {
        Ty::Str => true,
        Ty::Union { variants } => {
            let mut saw_str = false;
            for v in variants {
                match v {
                    Ty::Str => saw_str = true,
                    Ty::Nil => {}
                    _ => return false,
                }
            }
            saw_str
        }
        _ => false,
    }
}

/// A `<%= … %>` fixture value, made faithful to what Rails actually
/// loads.
///
/// RAILS RENDERS THE FIXTURE FILE TO TEXT FIRST. `password_digest:
/// <%= password_digest %>` is ERB over a YAML document: the tag's value
/// goes through `to_s` on its way into the document, and YAML then
/// reads that text back as a scalar. We bind the expression straight
/// into `instance.<column> = <expr>` instead, which skips the
/// stringification — so campfire's `users.yml`, whose preamble binds
/// `BCrypt::Password.create("secret123456")`, assigned the Password
/// OBJECT to a string column.
///
/// Under CRuby that is invisible: the object is stored as-is and
/// duck-types through every later read. Under spinel the object lands
/// in the String-typed slot as `"\xDD"` — one byte, no diagnostic —
/// and the next `BCrypt::Password.new` raises `invalid hash` out of
/// `_fixtures_load!`, which every `setup` runs. That was 60 of the
/// spinel suite lane's 288 tests, in whole controller files at a time.
///
/// Only a STRING column needs the wrap. For Int/Float/Bool the text
/// round-trip is `5` -> `"5"` -> `5`, which is what splicing the value
/// already does; wrapping those would be strictly wrong.
///
/// `String#to_s` is identity, so this costs nothing on the common case
/// where the tag already produced a String.
///
/// NOT the whole of `ActiveModel::Type::String#cast`: that maps `true`
/// to `"t"` and `false` to `"f"`, where `to_s` gives `"true"`/`"false"`.
/// A boolean interpolated into a string column is the one shape this
/// still gets wrong, and it is named here rather than silently rounded
/// off — the cast is a runtime branch on the value, not a wrap the
/// lowering can apply statically.
/// A YAML sequence for a stored array column (`lower::array_columns`),
/// which ingest carries as its JSON text, as the Array literal the
/// record keeps: the loader's save then writes it through
/// `ArrayColumn.dump`, as Rails casts it through the column type. Only
/// elements of the column's kind (integers or strings) are carried.
fn stored_array_value(model: &Model, column: &Symbol, raw: &str, ty: &Ty, app: &App) -> Option<Expr> {
    use crate::lower::typing::{lit_int, lit_str, with_ty};
    let col = app.schema.tables.get(&model.table.0)?.columns.iter().find(|c| &c.name == column)?;
    if !col.array_stored {
        return None;
    }
    let serde_json::Value::Array(elements) = serde_json::from_str::<serde_json::Value>(raw).ok()? else { return None };
    let ints = matches!(col.col_type, crate::schema::ColumnType::Integer | crate::schema::ColumnType::BigInt);
    let elements = elements
        .iter()
        .map(|e| match e {
            serde_json::Value::String(s) if !ints => Some(lit_str(s.clone())),
            _ if ints => e.as_i64().map(lit_int),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(with_ty(
        Expr::new(
            crate::span::Span::synthetic(),
            crate::expr::ExprNode::Array { elements, style: crate::expr::ArrayStyle::Brackets },
        ),
        ty.clone(),
    ))
}

fn unwrap_yaml_inspect(expr: &Expr) -> Expr {
    if let crate::expr::ExprNode::Send { recv: Some(inner), method, args, block: None, .. } = &*expr.node
        && method.as_str() == "inspect"
        && args.is_empty()
        && (matches!(&*inner.node, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Str { .. } })
            || matches!(
                &*inner.node,
                crate::expr::ExprNode::Send { method: inner_m, args: inner_a, block: None, .. }
                    if matches!(inner_m.as_str(), "to_json" | "to_s") && inner_a.is_empty()
            ))
    {
        return inner.clone();
    }
    expr.clone()
}

fn erb_value_for_column(expr: &Expr, ty: &Ty) -> Expr {
    let expr = unwrap_yaml_inspect(expr);
    if !is_string_column(ty) {
        return expr;
    }
    crate::lower::typing::with_ty(
        Expr::new(
            expr.span,
            crate::expr::ExprNode::Send {
                recv: Some(expr),
                method: Symbol::from("to_s"),
                args: vec![],
                block: None,
                parenthesized: true,
            },
        ),
        Ty::Str,
    )
}

fn enum_stored_value(
    model: &Model,
    column: &Symbol,
    raw: &str,
) -> Option<(Ty, String)> {
    let labels = model.enums.get(column)?;
    let Some((_, stored)) = labels.iter().find(|(label, _)| label == raw) else {
        // Not the text: the writer reads a String as a label, and the YAML's `-3` is a stored value.
        let stores_integers = labels.iter().any(|(_, stored)| matches!(stored, crate::expr::Literal::Int { .. }));
        return (stores_integers && raw.parse::<i64>().is_ok()).then(|| (Ty::Int, raw.to_string()));
    };
    match stored {
        crate::expr::Literal::Int { value } => Some((Ty::Int, value.to_string())),
        crate::expr::Literal::Str { value } => Some((Ty::Str, value.clone())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn belongs_to_fixture_resolves_namespaced_model_class_and_custom_table_fixture() {
        let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
            (
                "db/schema.rb",
                "ActiveRecord::Schema.define do\n  create_table \"profiles\" do |t|\n    t.string \"name\", null: false\n  end\n  create_table \"rules\" do |t|\n    t.integer \"profile_id\", null: false\n    t.string \"field\", null: false\n  end\n  create_table \"notes\" do |t|\n    t.integer \"subject_id\", null: false\n    t.string \"subject_type\", null: false\n  end\nend\n",
            ),
            (
                "app/models/application_record.rb",
                "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
            ),
            (
                "app/models/admin/profile.rb",
                "module Admin\n  class Profile < ApplicationRecord\n    self.table_name = \"profiles\"\n  end\nend\n",
            ),
            (
                "app/models/admin/rule.rb",
                "module Admin\n  class Rule < ApplicationRecord\n    self.table_name = \"rules\"\n    belongs_to :profile, class_name: \"Admin::Profile\"\n  end\nend\n",
            ),
            (
                "app/models/note.rb",
                "class Note < ApplicationRecord\n  belongs_to :subject, polymorphic: true\nend\n",
            ),
            (
                "test/fixtures/profiles.yml",
                "_fixture:\n  model_class: Admin::Profile\nadmin:\n  name: Admin\n",
            ),
            (
                "test/fixtures/rules.yml",
                "_fixture:\n  model_class: Admin::Rule\nadmin_title:\n  profile: admin\n  field: title\n",
            ),
            (
                "test/fixtures/notes.yml",
                "first:\n  subject: admin (Admin::Profile)\n",
            ),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ]
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();

        let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let lowered = lower_fixtures(&app);

        let rules = lowered
            .fixtures
            .iter()
            .find(|f| f.name.as_str() == "rules")
            .expect("rules fixture");
        let fk = rules.records[0]
            .fields
            .iter()
            .find(|f| f.column.as_str() == "profile_id")
            .expect("profile_id field");
        assert_eq!(
            fk.value,
            LoweredFixtureValue::FkLookup {
                target_fixture: Symbol::from("profiles"),
                target_label: Symbol::from("admin"),
            }
        );

        let notes = lowered
            .fixtures
            .iter()
            .find(|f| f.name.as_str() == "notes")
            .expect("notes fixture");
        let poly_fk = notes.records[0]
            .fields
            .iter()
            .find(|f| f.column.as_str() == "subject_id")
            .expect("subject_id field");
        assert_eq!(
            poly_fk.value,
            LoweredFixtureValue::FkLookup {
                target_fixture: Symbol::from("profiles"),
                target_label: Symbol::from("admin"),
            }
        );

        // Go fixture emission must order loaders by FK dependencies so `profiles`
        // loads before `notes` (even though `notes.yml` precedes `profiles.yml` alphabetically).
        let go_file = crate::emit::go::fixture::emit_go_fixtures(&app);
        let profiles_pos = go_file.content.find("ProfilesLoadAll()").expect("ProfilesLoadAll");
        let notes_pos = go_file.content.find("NotesLoadAll()").expect("NotesLoadAll");
        let rules_pos = go_file.content.find("RulesLoadAll()").expect("RulesLoadAll");
        assert!(profiles_pos < notes_pos, "profiles must load before notes in Go setupTest");
        assert!(profiles_pos < rules_pos, "profiles must load before rules in Go setupTest");

        // Verify a conflicting conventional fixture (`admin_profiles.yml` declaring another
        // `model_class`) does not shadow `profiles.yml` for `Admin::Profile`.
        let mut app_with_conflict = app.clone();
        let mut conflicting = app.fixtures[0].clone();
        conflicting.name = Symbol::from("admin_profiles");
        conflicting.path = Symbol::from("admin_profiles");
        conflicting.model_class = Some(Symbol::from("Legacy::Profile"));
        app_with_conflict.fixtures.push(conflicting);
        assert_eq!(
            fixture_name_for_target("Admin::Profile", &app_with_conflict),
            Some(Symbol::from("profiles"))
        );

        // When no fixture targets `Admin::Profile` and `admin_profiles.yml` declares a
        // conflicting explicit `model_class`, do not fall back to `admin_profiles`:
        // nullable references are skipped and NOT NULL (`nil_until_saved`) columns fall
        // back to `0` instead of an `FkLookup` into the wrong class's fixture set.
        let mut app_conflict_only = app_with_conflict.clone();
        app_conflict_only.fixtures.retain(|f| f.name.as_str() != "profiles");
        assert_eq!(fixture_name_for_target("Admin::Profile", &app_conflict_only), None);
        let lowered_conflict = lower_fixtures(&app_conflict_only);
        let rules_conflict = lowered_conflict
            .fixtures
            .iter()
            .find(|f| f.name.as_str() == "rules")
            .expect("rules fixture");
        assert!(
            !rules_conflict
                .records[0]
                .fields
                .iter()
                .any(|f| f.column.as_str() == "profile_id"),
            "nullable belongs_to must not emit FkLookup into conflicting fixture set"
        );
        let mut app_conflict_not_null = app_conflict_only.clone();
        if let Some(table) = app_conflict_not_null.schema.tables.get_mut(&Symbol::from("rules")) {
            if let Some(col) = table.columns.iter_mut().find(|c| c.name.as_str() == "profile_id") {
                col.nil_until_saved = true;
            }
        }
        let lowered_conflict_nn = lower_fixtures(&app_conflict_not_null);
        let rules_conflict_nn = lowered_conflict_nn
            .fixtures
            .iter()
            .find(|f| f.name.as_str() == "rules")
            .expect("rules fixture");
        let nn_fk = rules_conflict_nn.records[0]
            .fields
            .iter()
            .find(|f| f.column.as_str() == "profile_id")
            .expect("NOT NULL profile_id fallback");
        assert_eq!(
            nn_fk.value,
            LoweredFixtureValue::Literal {
                ty: Ty::Int,
                raw: "0".to_string(),
            }
        );

        // Also verify table-name inference when `profiles.yml` omits `_fixture: model_class:`:
        // both target selection and `lower_fixtures` must resolve `Admin::Profile` and its fields.
        let mut app_without_model_class = app;
        if let Some(pf) = app_without_model_class
            .fixtures
            .iter_mut()
            .find(|f| f.name.as_str() == "profiles")
        {
            pf.model_class = None;
        }
        assert_eq!(
            fixture_name_for_target("Admin::Profile", &app_without_model_class),
            Some(Symbol::from("profiles"))
        );
        let profiles_fixture = app_without_model_class
            .fixtures
            .iter()
            .find(|f| f.name.as_str() == "profiles")
            .expect("profiles fixture");
        assert!(
            matches!(
                profiles_fixture.accessor_signature(&app_without_model_class.models),
                Ty::Fn(fn_ty) if matches!(
                    fn_ty.ret.as_ref(),
                    Ty::Class { id, .. } if id.0.as_str() == "Admin::Profile"
                )
            ),
            "inferred fixture accessor must return Admin::Profile"
        );
        let lowered_without_mc = lower_fixtures(&app_without_model_class);
        let profiles = lowered_without_mc
            .fixtures
            .iter()
            .find(|f| f.name.as_str() == "profiles")
            .expect("profiles fixture");
        assert_eq!(profiles.class, ClassId(Symbol::from("Admin::Profile")));
        assert!(
            profiles.records[0].fields.iter().any(|f| f.column.as_str() == "name"),
            "profiles fixture fields should lower against inferred Admin::Profile model"
        );
    }

    #[test]
    fn explicit_sti_model_class_resolves_base_model_columns() {
        let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
            (
                "db/schema.rb",
                "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"people\" do |t|\n    t.string \"type\"\n    t.string \"name\"\n  end\nend\n",
            ),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
            ("app/models/person.rb", "class Person < ApplicationRecord\nend\n"),
            ("app/models/employee.rb", "class Employee < Person\nend\n"),
            (
                "test/fixtures/people.yml",
                "_fixture:\n  model_class: Employee\nalice:\n  type: Employee\n  name: Alice\n",
            ),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ]
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();

        let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let lowered = lower_fixtures(&app);
        let people = lowered
            .fixtures
            .iter()
            .find(|f| f.name.as_str() == "people")
            .expect("people fixture");
        assert_eq!(people.class, ClassId(Symbol::from("Employee")));
        assert!(
            people.records[0].fields.iter().any(|f| f.column.as_str() == "name"),
            "STI subclass fixture must lower base model columns"
        );
        assert!(
            people.records[0].fields.iter().any(|f| f.column.as_str() == "type"),
            "STI subclass fixture must preserve type column"
        );
        // Conventional fixture `people.yml` with explicit STI `model_class: Employee`
        // must still resolve for associations targeting its base model `Person`.
        assert_eq!(
            fixture_name_for_target("Person", &app),
            Some(Symbol::from("people"))
        );
        // Go v2 fixture emission must construct STI subclasses with `NewEmployee()`
        // (initializing the embedded `*Person`) and preserve nullable column converters.
        let v2_files = crate::emit::go::emit_v2_test_files(&app);
        let go_fixtures = v2_files
            .iter()
            .find(|f| f.path.to_string_lossy().ends_with("fixtures_test.go"))
            .expect("Go v2 fixtures_test.go");
        assert!(
            go_fixtures.content.contains("NewEmployee()"),
            "Go STI fixture loader must use NewEmployee() constructor:\n{}",
            go_fixtures.content
        );
        assert!(
            !go_fixtures.content.contains("&Employee{}"),
            "Go STI fixture loader must not leave embedded *Person nil:\n{}",
            go_fixtures.content
        );
        assert!(
            go_fixtures.content.contains("OptString(\"Alice\")"),
            "Go STI fixture loader must apply base model nullable converters:\n{}",
            go_fixtures.content
        );

        // Unrelated explicit model_class still refuses table-name fallback.
        let mut app_unrelated = app;
        app_unrelated.fixtures[0].model_class = Some(Symbol::from("Legacy::Stranger"));
        let lowered_unrelated = lower_fixtures(&app_unrelated);
        assert!(
            lowered_unrelated.fixtures[0].records[0].fields.is_empty(),
            "unrelated explicit model_class must not fall back to table name"
        );
    }
}
