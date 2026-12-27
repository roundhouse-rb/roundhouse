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

use crate::dialect::{Association, Fixture, FixtureFileBlob, FixtureValue, Model};
use crate::expr::Expr;
use crate::ident::{ClassId, Symbol};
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

fn lower_fixture(fixture: &Fixture, app: &App) -> LoweredFixture {
    // From the PATH, not the flattened name: a fixture in a
    // subdirectory is namespaced (`push/subscriptions` ->
    // `Push::Subscription`), and `singularize_camelize` over the
    // flattened `push_subscriptions` names `PushSubscription` — a class
    // no model registers, so `model` below comes back `None` and every
    // field is dropped as "not a known column".
    let default_class = fixture.class_id();
    let model = app
        .models
        .iter()
        .find(|m| m.name == default_class)
        .or_else(|| {
            // Flat fixture file for a namespaced model whose table name matches
            // the fixture set (e.g. `test/fixtures/access_profiles.yml` for
            // `Admin::AccessProfile` with `table_name = "access_profiles"`):
            // resolve uniquely by table name when no top-level model matches.
            let mut by_table = app.models.iter().filter(|m| m.table.0 == fixture.name);
            let only = by_table.next()?;
            by_table.next().is_none().then_some(only)
        });
    let class = model.map(|m| m.name.clone()).unwrap_or(default_class);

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
                let target_fixture = Symbol::from(
                    crate::naming::pluralize_snake(class.as_str()).as_str(),
                );
                let known = app
                    .fixtures
                    .iter()
                    .find(|f| f.name.as_str() == target_fixture.as_str())
                    .map(|f| f.records.keys().any(|l| l.as_str() == label))
                    .unwrap_or(false);
                if !known && !starts_nil {
                    continue;
                }
                return Some(vec![
                    LoweredFixtureField {
                        column: foreign_key.clone(),
                        value: LoweredFixtureValue::FkLookup {
                            target_fixture,
                            target_label: Symbol::from(label.as_str()),
                        },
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
                let target_fixture = Symbol::from(
                    crate::naming::pluralize_snake(target.0.as_str()).as_str(),
                );
                let target_label = Symbol::from(value);
                let referenced = app
                    .fixtures
                    .iter()
                    .find(|f| f.name.as_str() == target_fixture.as_str());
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
        }
    }
    None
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
