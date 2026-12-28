//! The database-schema IR: tables, columns, indexes, and foreign keys
//! in target-neutral form. `ingest::schema` builds it from
//! `db/schema.rb` — or by folding `db/migrate/*.rb` in timestamp order
//! when no schema.rb ships — and `ingest::sequel_migration` produces
//! the same shape for non-Rails apps. This is the pipeline's root
//! type-evidence source: model ingest derives each model's attribute
//! types from its table's columns, so a column's `ColumnType` and
//! `nullable` flag decide the `Ty` (and the `T | Nil` unions) every
//! target ultimately emits.

pub mod generated;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::ident::{Symbol, TableRef};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Schema {
    pub tables: IndexMap<Symbol, Table>,
    /// The grammar application ingest read this schema's CHECKs under,
    /// which records whose SQL their text is. `Portable` when nothing
    /// says: every schema built or ingested outside an application.
    #[serde(default, skip_serializing_if = "generated::GeneratedExpressionDialect::is_portable")]
    pub expression_dialect: generated::GeneratedExpressionDialect,
    /// `create_schema "name"`, in order: the PostgreSQL schemas Rails'
    /// `db:schema:load` creates before anything goes into them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemas: Vec<Symbol>,
    /// `enable_extension "name"` (or `"schema.name"`), in order, less any
    /// a later `disable_extension` removed: what Rails' PostgreSQL adapter
    /// creates ahead of the tables. Column typing never reads them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<Extension>,
    /// Database-specific SQL default expressions (e.g. `gen_random_uuid()`,
    /// `statement_timestamp()`) left out of portable `Column::default_expression`
    /// so SQLite DDL stays portable, keyed by `table -> column -> sql`, and
    /// emitted on PostgreSQL DDL (`Dialect::Postgres`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub postgres_default_expressions: std::collections::BTreeMap<Symbol, std::collections::BTreeMap<Symbol, String>>,
    /// Where an unqualified `enable_extension` may have gone, while migrations are folded; empty for `public`.
    #[serde(skip)]
    pub unqualified_extension_schemas: Vec<String>,
}

/// One `enable_extension`: the extension, and the schema it goes into
/// when the name is qualified (`"extensions.pgcrypto"`). Unqualified, it
/// goes into the first schema on the search path, as PostgreSQL puts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Extension {
    pub name: Symbol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Symbol>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub name: Symbol,
    pub columns: Vec<Column>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub check_constraints: Vec<CheckConstraint>,
    /// A plain `create_table id: false` declaration with no later key or
    /// id-column changes. False also means unknown: retain the default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub known_keyless: bool,
    /// A composite primary key's columns in key order (structure.sql's
    /// `PRIMARY KEY (shop_id, id)`). No column is flagged `primary_key`
    /// for one: a model keys its records on its declared
    /// `self.primary_key` (`ingest::app::key_composite_tables`, or
    /// `lower::composite_key` for several columns), and a model that
    /// declares none is refused, since Rails keys it on every
    /// column here and this compiler does not yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub primary_key_columns: Vec<Symbol>,
    /// `create_virtual_table "message_search_index", "fts5", ["body",
    /// "tokenize=porter"]` — a table the DB builds from a MODULE rather
    /// than from a column list. It has no rowid column of its own, no
    /// types, and no indexes, so the DDL renderer takes a different
    /// branch entirely; everything else about it is a table, which is
    /// why it lives here rather than in a parallel collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_module: Option<VirtualModule>,
    /// `create_view`'s query: the DDL makes the view, whose rows are the query's, not a table of these columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewDefinition>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewDefinition {
    pub sql: String,
    pub materialized: bool,
    /// scenic's `materialized: { no_data: true }`: no rows until it is refreshed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_data: bool,
}

/// The module and argument list of a `create_virtual_table`. Rendered
/// back verbatim — the arguments are the module's own DSL (fts5 takes
/// column names AND `tokenize=…` options in one list), so parsing them
/// into anything finer would be inventing a grammar per module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VirtualModule {
    pub module: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: Symbol,
    pub col_type: ColumnType,
    pub nullable: bool,
    pub default: Option<String>,
    /// A database expression is distinct from the model's literal default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_expression: Option<String>,
    /// Target lowering may leave computed defaults on the legacy persistence path.
    #[serde(skip)]
    pub legacy_default_persistence: bool,
    /// A key, an enum's column, or a column with no default, that the ruby family holds as Rails' nil on a record not
    /// saved yet (`refuses_null`); the others keep a sentinel, which an Integer enum reads as the label stored as 0.
    #[serde(skip)]
    pub nil_until_saved: bool,
    /// An enum's column of the ruby family, whose write keeps the input's own type until it is cast.
    #[serde(skip)]
    pub enum_input_kept: bool,
    /// The table's own type and default, for the DDL, where `lower::attribute_column_types` replaced them.
    #[serde(skip)]
    pub in_database: Option<Box<(ColumnType, Option<String>)>>,
    /// An integer column's `limit:`, in bytes, below 8. Not a `smallint`'s: Rails' SQLite type reads none from that name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integer_limit: Option<u8>,
    pub primary_key: bool,
    /// The SQL expression and storage mode of a generated column. The
    /// declared `col_type` remains the column's result type; generated
    /// columns are not writable by application inserts or updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<GeneratedColumn>,
    /// Ingest-only evidence for generated-expression validation. Some
    /// database types (for example `inet`, PostgreSQL enums, and fixed
    /// `character`) normalize to `String { limit: None }` or `Text` for
    /// Roundhouse's ordinary-column typing. `Some(false)` records that
    /// the original type does not have the portable text semantics
    /// required by the supported generated-expression grammar. The same
    /// negative evidence also guards custom-qualified JSON types after
    /// normalization: their built-in JSON semantics are not proven. `None`
    /// means the normalized `col_type` is sufficient evidence. This is
    /// sparse so well-represented ordinary types retain their serialized form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_text_compatible: Option<bool>,
    /// Ingest-only evidence for generated integer-expression validation.
    /// Integer-like source types such as `smallint`, `serial`, and types
    /// with discarded typmods normalize to `ColumnType::Integer`, but are
    /// not faithful PostgreSQL `int4` results. `Some(false)` retains that
    /// negative evidence; `None` means the normalized type is sufficient.
    /// This stays sparse so ordinary integer columns keep their serialized
    /// form and application typing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_int4_compatible: Option<bool>,    /// A PostgreSQL array column (`t.bigint "tag_ids", array: true`):
    /// Rails reads an `Array` of `col_type`, or nil when the column is
    /// nullable and unset. `col_type` stays the element type, as Rails'
    /// own column metadata keeps it. Sparse, so a non-array column keeps
    /// its serialized form.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub array: bool,
    /// The target stores this array column as an Array: set by
    /// `lower::array_columns::store_arrays` on the ruby family, where it
    /// is typed `Array[<element>]` and kept in SQLite as JSON text. Every
    /// other target reads the element, as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub array_stored: bool,
    /// A NOT NULL number column a strict target's lowering holds nilable
    /// (`nullable` set on its copy of the schema), because Rails reads it
    /// as nil until it is assigned and a presence validation rejects that
    /// (`lower::validations::hold_unset_presence_columns`). Its public
    /// reader still answers the column's own type. Lowering-only.
    #[serde(skip)]
    pub unset_until_assigned: bool,
    /// Ingest-only evidence: the column declares `collation:`. Its
    /// database compares the column's text under that collation, which
    /// may ignore case, so no CHECK comparing it is rewritten for SQLite
    /// (`carry_postgres_check`).
    #[serde(skip)]
    pub collated: bool,
}

impl Table {
    pub fn as_in_database(&self) -> std::borrow::Cow<'_, Table> {
        if self.columns.iter().all(|c| c.in_database.is_none()) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut table = self.clone();
        for column in &mut table.columns {
            if let Some(own) = column.in_database.take() {
                (column.col_type, column.default) = *own;
            }
        }
        std::borrow::Cow::Owned(table)
    }
}

impl Schema {
    /// A column's database-evaluated default for the active SQL dialect:
    /// its portable `default_expression`, or on PostgreSQL a PostgreSQL-only
    /// default expression retained in `postgres_default_expressions`
    /// (e.g. `gen_random_uuid()`).
    pub fn persisted_computed_default<'a>(&'a self, table: &Symbol, col: &'a Column) -> Option<&'a str> {
        if let Some(sql) = col.persisted_computed_default() {
            return Some(sql);
        }
        if !col.legacy_default_persistence
            && !col.primary_key
            && crate::emit::shared::schema_sql::Dialect::current() == crate::emit::shared::schema_sql::Dialect::Postgres
        {
            return self
                .postgres_default_expressions
                .get(table)
                .and_then(|cols| cols.get(&col.name))
                .map(String::as_str)
                .filter(|sql| is_computed_sql_default(sql));
        }
        None
    }
}

fn is_computed_sql_default(sql: &str) -> bool {
    !(sql.len() >= 2
        && sql.starts_with('\'')
        && sql.ends_with('\'')
        && !sql[1..sql.len() - 1].replace("''", "").contains('\''))
}

impl Column {
    /// The bytes Rails' integer type checks a value against: SQLite's takes the declared `limit:`, PostgreSQL's its own type's.
    pub fn integer_bytes(&self, postgres: bool) -> Option<i64> {
        match (&self.col_type, self.integer_limit) {
            (ColumnType::Integer, Some(1 | 2)) if postgres => Some(2),
            (ColumnType::Integer, _) if postgres => Some(4),
            (ColumnType::BigInt, _) if postgres => Some(8),
            (ColumnType::Integer | ColumnType::BigInt, limit) => Some(limit.map_or(8, i64::from)),
            // Not a reference with none, whose key may be a uuid or a String.
            (ColumnType::Reference { .. }, Some(_)) => self.declared_bytes(postgres),
            _ => None,
        }
    }

    /// The bytes a save checks this column's number against. Not `integer_bytes`: a reference has them too, and a column that
    /// declares none is left to the database.
    pub fn declared_bytes(&self, postgres: bool) -> Option<i64> {
        let limit = i64::from(self.integer_limit?);
        Some(if !postgres { limit } else if limit <= 2 { 2 } else if limit <= 4 { 4 } else { 8 })
    }

    /// Whether the record's slot for a column that is not the key holds nil.
    pub fn holds_nil(&self) -> bool {
        (self.nullable || self.nil_until_saved) && !self.primary_key
    }

    /// Not `!nullable`: a NOT NULL column a record holds nil until assigned is `nullable` too.
    pub fn refuses_null(&self) -> bool {
        !self.nullable || self.nil_until_saved
    }

    pub(crate) fn starts_nil_though_not_null(&self) -> bool {
        // The save stamps these two, so no unassigned one reaches the row.
        let stamped = matches!(self.col_type, ColumnType::DateTime) && matches!(self.name.as_str(), "created_at" | "updated_at");
        !self.nullable && !self.primary_key && !stamped && self.default.is_none() && self.default_expression.is_none() && self.generated.is_none()
    }

    pub fn persisted_computed_default(&self) -> Option<&str> {
        if self.legacy_default_persistence { None } else { self.computed_default() }
    }

    /// A database-evaluated default, distinct from a quoted SQL literal.
    pub fn computed_default(&self) -> Option<&str> {
        self.default_expression.as_deref().filter(|sql| is_computed_sql_default(sql))
    }

    /// The schema default a target reads. An array column's `[]` counts
    /// only where the target stores the Array.
    /// A date or time column's literal default, as a record stores one (`format_db_date`, `format_db_time`); `None` for
    /// a text `db/schema.rb` does not write.
    pub fn temporal_default(&self) -> Option<String> {
        let raw = self.stored_default()?.trim();
        if matches!(self.col_type, ColumnType::Time | ColumnType::Clock) {
            return crate::lower::clock_columns::stored_text(raw);
        }
        let digits = |text: &str, shape: &str| {
            text.len() == shape.len() && text.bytes().zip(shape.bytes()).all(|(c, s)| if s == b'0' { c.is_ascii_digit() } else { c == s })
        };
        let (day, clock) = raw.split_once(' ').unwrap_or((raw, "00:00:00"));
        if !digits(day, "0000-00-00") || !("01".."13").contains(&&day[5..7]) || !("01".."32").contains(&&day[8..]) {
            return None;
        }
        match self.col_type {
            ColumnType::Date => (day.len() == raw.len()).then(|| day.to_string()),
            ColumnType::DateTime => {
                let (seconds, fraction) = clock.split_once('.').unwrap_or((clock, "0"));
                let in_day = digits(seconds, "00:00:00") && &seconds[..2] < "24" && &seconds[3..5] < "60" && &seconds[6..] < "60";
                (in_day && (1..=6).contains(&fraction.len()) && fraction.bytes().all(|c| c.is_ascii_digit()))
                    .then(|| format!("{day} {seconds}.{fraction:0<6}"))
            }
            _ => None,
        }
    }

    pub fn stored_default(&self) -> Option<&str> {
        if self.array && !self.array_stored {
            return None;
        }
        self.default.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GeneratedColumn {
    /// Source SQL retained from `as:` or `GENERATED ALWAYS AS (...)`.
    pub expression: String,
    pub storage: GeneratedColumnStorage,
    /// The expression is the app's own database's SQL, outside the grammar
    /// SQLite and PostgreSQL read alike (`config/database.yml` names another
    /// database than SQLite): only a tree that runs on that database carries it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratedColumnStorage {
    Stored,
    Virtual,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ColumnType {
    Integer,
    BigInt,
    Float,
    Decimal { precision: Option<u8>, scale: Option<u8> },
    String { limit: Option<u32> },
    Text,
    Boolean,
    Date,
    DateTime,
    Time,
    /// Not `Time`, which the targets with no cast for a time of day keep: a `t.time` column on the ruby family.
    Clock,
    Binary,
    /// `t.json` — retained separately from PostgreSQL `jsonb` for faithful
    /// schema round-trips; shared model storage remains serialized text.
    Json,
    /// `t.jsonb` — distinct from `t.json` for faithful PostgreSQL schema
    /// round-trips. Both JSON variants share serialized-text model storage.
    Jsonb,
    /// `t.hstore`: PostgreSQL's Hash of Strings, each value a String or nil. Stored as the text PostgreSQL prints
    /// (`"a"=>"1", "b"=>NULL`), TEXT on SQLite.
    Hstore,
    /// `t.uuid` — a Postgres `uuid` column. SQLite has no uuid type, so
    /// storage is TEXT (the 36-char canonical form); typing is a String.
    /// Not modeled as `String` at ingest so a schema round-trip and a
    /// per-dialect renderer can still tell the two apart.
    Uuid,
    /// `t.interval` — a Postgres `interval` column. SQLite stores the
    /// canonical whole-second count as INTEGER. The public reader is an
    /// `ActiveSupport::Duration`; keeping a distinct variant lets
    /// PostgreSQL DDL still say `interval`.
    Interval,
    Reference { table: TableRef },
}

impl ColumnType {
    pub(crate) fn stores_sql_literal_default_as_text(&self) -> bool {
        matches!(self, Self::String { .. } | Self::Text | Self::Json | Self::Jsonb | Self::Hstore | Self::Uuid)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Index {
    pub name: Symbol,
    pub columns: Vec<Symbol>,
    /// SQL index keys are expressions, never a list of physical columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    pub unique: bool,
    /// PostgreSQL's `USING <access_method>`, when present in the source.
    /// `None` is the database default (btree). The method is retained
    /// because substituting btree can fail or remove index support for queries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub using: Option<String>,
    /// A partial index's predicate, the SQL of `t.index …, where:` (or
    /// of `CREATE INDEX … WHERE` in `structure.sql`) as the source
    /// database's dumper wrote it. On a unique index it decides which
    /// rows the uniqueness applies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForeignKey {
    #[serde(alias = "from_column", deserialize_with = "deserialize_key_columns")]
    pub from_columns: Vec<Symbol>,
    pub to_table: TableRef,
    #[serde(alias = "to_column", deserialize_with = "deserialize_key_columns")]
    pub to_columns: Vec<Symbol>,
    pub on_delete: ReferentialAction,
    pub on_update: ReferentialAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferrable: Option<Deferrable>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Deferrable {
    Immediate,
    Deferred,
}

fn deserialize_key_columns<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<Symbol>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Columns { One(Symbol), Many(Vec<Symbol>) }
    Ok(match Columns::deserialize(input)? { Columns::One(c) => vec![c], Columns::Many(cs) => cs })
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckConstraint {
    pub name: Option<String>,
    pub expression: String,
    /// `validate: false` on PostgreSQL emits `NOT VALID` (still enforces all new rows).
    #[serde(default = "default_true")]
    pub validated: bool,
    /// Ingest-only: the PostgreSQL text `expression` was rewritten from
    /// for SQLite (`carry_postgres_check`). PostgreSQL rereads that text
    /// when a column it names changes, so ingest carries it again then.
    #[serde(skip)]
    pub carried_from: Option<String>,
}

/// Column a `pluck` or `pick` argument selects.
///
/// Rails 8.1.4 selects a real `id` column from `pluck(:id)`. `:id` is
/// the primary-key alias only when the table has no column of that
/// name. `ids` does not use this: that terminal always reads the key,
/// which the caller expresses with `id_is_column: false`.
///
/// `Relation#pluck` applies the same rule against `schema_columns`.
pub fn pluck_argument(requested: Symbol, id_is_column: bool, primary_key: Option<&Symbol>) -> Symbol {
    if requested.as_str() == "id" && !id_is_column {
        primary_key.cloned().unwrap_or(requested)
    } else {
        requested
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferentialAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

/// One `db/migrate/<version>_<name>.rb`, as `rails db:migrate` runs it:
/// the version it records in `schema_migrations` and the schema changes
/// it makes, in order. Kept beside the folded [`Schema`] (which only
/// says where the migrations end up) so an emitted app can bring an
/// existing database up to date, as Rails' `db:migrate` does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Migration {
    /// The filename's leading digits (`20260913000001`).
    pub version: String,
    /// The migration's file, for messages.
    pub file: String,
    pub steps: Vec<MigrationStep>,
    /// Why the steps above are not the whole migration: a verb the fold
    /// does not model, or Ruby beside the verbs (a backfill). Such a
    /// migration is not run by the emitted `db:migrate` (it stops and
    /// names it), since recording it as applied would claim an effect it
    /// never had; a fresh database still gets its end state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_renderable: Option<String>,
    /// Whether the app's schema (`Schema.statements`) already has its
    /// changes: loading the schema records it as applied, as Rails'
    /// `assume_migrated_upto_version` does with schema.rb's `version:`. A
    /// migration newer than schema.rb is not, and `db:prepare` runs it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_schema: bool,
}

/// A schema change as a database applies it. The tables carried are the
/// state the change leaves (and, for a rebuild, the state before), so the
/// DDL is rendered from the same definitions the fold computed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MigrationStep {
    /// `create_table`, with the indexes declared in its block.
    CreateTable { table: Table },
    DropTable { name: Symbol },
    RenameTable { from: Symbol, to: Symbol },
    /// `add_column`, `add_timestamps`, `add_reference`: `ALTER TABLE ...
    /// ADD COLUMN`, one column each.
    AddColumns { table: Symbol, columns: Vec<Column> },
    RenameColumn { table: Symbol, from: Symbol, to: Symbol },
    /// A change SQLite cannot make in place (`remove_column`,
    /// `change_column`, `change_column_null`, `change_column_default`):
    /// the table is copied into its new definition, as Rails' SQLite
    /// adapter does (`alter_table`).
    RebuildTable { before: Table, after: Table },
    /// An index the change added (`add_index`, `add_reference`'s, a
    /// renamed one under its new name), with the table it indexes.
    AddIndex { table: Table, index: Index },
    /// An index the change removed (or a renamed one's old name).
    RemoveIndex { name: Symbol },
    /// `execute "UPDATE ..."`: SQL that changes data and not the schema,
    /// run as written.
    Execute { sql: String },
}
