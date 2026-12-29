//! One descriptor for a column whose stored type, public read, and write
//! normalization are not the scalar itself.
//!
//! Temporal columns (`date`, `datetime`, `time`) store ISO-8601 text and
//! expose a native Date or Time. An `interval` column stores a whole-second
//! count as text and exposes `ActiveSupport::Duration`. Schema-less JSON
//! (`t.json`, `t.jsonb`, or `serialize …, coder: JSON`) stores text and
//! exposes the decoded value through `RoundhouseJsonColumn`, and so does
//! PostgreSQL's `t.hstore`, over that type's own text. Reader, writer,
//! hydration, `[]`, and Arel's formatting ask this slot instead of matching
//! those column types again. Dialect DDL keeps its own type names.
//!
//! Enum label mapping stays outside: it rewrites a scalar slot, it does
//! not change storage. `has_json` stays outside too — a keyed JSON
//! schema is not this codec.

use crate::dialect::Model;
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};
use crate::schema::{Column, ColumnType};
use crate::span::Span;
use crate::ty::Ty;

use super::typing::with_ty;

/// How a temporal, JSON, or encrypted column crosses the storage boundary.
#[derive(Clone, Copy)]
enum Codec {
    /// `@<col>_raw`. Date and time store ISO text. An interval stores
    /// whole seconds as an integer. Which reads return the logical
    /// value follows `Logical`: `date` and interval `[]` are logical,
    /// timestamps' `[]` is stored text, and only an interval's
    /// `attributes` entry is the cast value.
    Temporal { logical: Logical },
    /// Serialized text in `@<col>`. The public value is untyped.
    Json,
    /// ActiveRecord::Encryption ciphertext envelope in `@<col>`.
    Encrypted(super::encrypts::EncryptedOpts),
}

#[derive(Clone, Copy)]
enum Logical {
    Date,
    Time,
    Clock,
    Duration,
}

impl Logical {
    fn ty(self) -> Ty {
        match self {
            Logical::Date => Ty::Date,
            Logical::Time | Logical::Clock => Ty::Time,
            Logical::Duration => Ty::Class {
                id: ClassId(Symbol::from("ActiveSupport::Duration")),
                args: vec![].into(),
            },
        }
    }

    fn parse(self) -> &'static str {
        match self {
            Logical::Date => "parse_db_date",
            Logical::Time => "parse_db_time",
            Logical::Clock => "parse_db_clock",
            Logical::Duration => "parse_db_interval",
        }
    }

    fn format(self) -> &'static str {
        match self {
            Logical::Date => "format_db_date",
            Logical::Time => "format_db_time",
            Logical::Clock => "format_db_clock",
            Logical::Duration => "format_db_interval",
        }
    }

    /// `[]` returns the native value for a date, a time of day and an interval.
    /// Timestamps stay on stored text.
    fn index_reads_logical(self) -> bool {
        matches!(self, Logical::Date | Logical::Clock | Logical::Duration)
    }

    /// Date and timestamps keep stored text in `attributes`. An
    /// interval's cast value is the duration Rails puts in the hash, and a
    /// time of day its Time.
    fn attributes_read_logical(self) -> bool {
        matches!(self, Logical::Clock | Logical::Duration)
    }

    /// Date and time are ISO text. An interval is a whole-second count,
    /// so SQLite `ORDER BY` follows numeric order.
    fn stored_ty(self) -> Ty {
        match self {
            Logical::Date | Logical::Time | Logical::Clock => Ty::Str,
            Logical::Duration => Ty::Int,
        }
    }
}

/// Storage, read coercion, and write normalization for one column.
pub struct ColumnSlot<'a> {
    col: &'a Column,
    codec: Option<Codec>,
    /// A JSON column a `store` declares, read and written through Rails' indifferent coder.
    store: bool,
    /// A PostgreSQL `hstore` column, held and written as a json one is over its own text.
    hstore: bool,
    /// A JSON column `serialize` or `store` declares, whose change in place Rails finds by its dump, where a json
    /// column's type compares the decoded value.
    serialized: bool,
    /// `serialize :col, coder: Coder, default: …`: the coder class and the default a new record reads.
    coded: Option<super::serialize::CodedSerializeDecl>,
    /// `encrypts :col` layered over a serialized/JSON column (`serialize :credentials, coder: JSON`
    /// + `encrypts :credentials`): the stored text is encrypted JSON, so reads decrypt before
    /// JSON decode and writes encrypt after JSON dump.
    encrypted: Option<super::encrypts::EncryptedOpts>,
}

impl<'a> ColumnSlot<'a> {
    /// Classify `col` on `model`. A `has_json` column keeps its keyed
    /// accessors, so a `json`/`jsonb` type there is not this codec.
    pub fn classify(col: &'a Column, model: &Model) -> Self {
        let coded = super::serialize::coded_serialize_decls(model).into_iter().find(|d| d.column == col.name);
        let encrypted = if super::encrypts::is_encryptable_column(col) {
            super::encrypts::encrypts_decls(model).into_iter().find(|d| d.column == col.name).map(|d| d.opts)
        } else {
            None
        };
        let codec = if coded.is_some() {
            Some(Codec::Json)
        } else {
            codec_for(&col.col_type, is_generic_json(col, model))
                .or_else(|| encrypted.map(Codec::Encrypted))
        };
        let store = matches!(codec, Some(Codec::Json)) && super::serialize::json_store_columns(model).contains(&col.name);
        let serialized = matches!(codec, Some(Codec::Json)) && super::serialize::json_serialize_columns(model).contains(&col.name);
        let hstore = matches!(codec, Some(Codec::Json)) && col.col_type == ColumnType::Hstore && coded.is_none() && !store && !serialized;
        let json_encrypted = if matches!(codec, Some(Codec::Json)) { encrypted } else { None };
        Self { col, codec, store, hstore, serialized, coded, encrypted: json_encrypted }
    }

    pub fn is_temporal(&self) -> bool {
        matches!(self.codec, Some(Codec::Temporal { .. }))
    }

    /// A `serialize` column through a coder class ([`super::serialize::coded_serialize_decls`]).
    pub fn is_coded(&self) -> bool {
        self.coded.is_some()
    }

    /// A coded column whose declaration gives its own `default:`, which stands over the schema's.
    pub fn coded_default(&self) -> bool {
        self.coded.as_ref().is_some_and(|c| c.default.is_some())
    }

    pub fn is_json(&self) -> bool {
        matches!(self.codec, Some(Codec::Json))
    }

    /// `RoundhouseJsonColumn`'s `load`, `dump` or `hold` for the text this column stores.
    fn json_method(&self, name: &str) -> String {
        let kind = if self.store { "_store" } else if self.hstore { "_hstore" } else { "" };
        format!("{name}{kind}")
    }

    fn settle_method(&self) -> String {
        if self.serialized && !self.store { "settle_serialized".to_string() } else { self.json_method("settle") }
    }

    pub fn is_store(&self) -> bool {
        self.store
    }

    /// A PostgreSQL `hstore` column of its own type (not `serialize`d or a `store`).
    pub fn is_hstore(&self) -> bool {
        self.hstore
    }

    pub fn is_serialized(&self) -> bool {
        self.serialized
    }

    pub fn is_encrypted(&self) -> bool {
        matches!(self.codec, Some(Codec::Encrypted(_)))
    }

    pub fn storage_name(&self) -> Symbol {
        storage_name(self.col)
    }

    /// `(logical type, parser, formatter)` for a temporal column.
    pub fn temporal_seam(&self) -> Option<(Ty, &'static str, &'static str)> {
        let Codec::Temporal { logical, .. } = self.codec? else {
            return None;
        };
        Some((logical.ty(), logical.parse(), logical.format()))
    }

    /// Public reader, when it is not the storage ivar. The temporal
    /// return is always nilable: an unset timestamp reads as nil even
    /// on a `null: false` column until a write lands.
    pub fn coerced_reader(&self) -> Option<(Expr, Ty)> {
        match self.codec? {
            Codec::Temporal { logical, .. } => {
                let ret = Ty::Union { variants: vec![logical.ty(), Ty::Nil].into() };
                Some((self.temporal_reader(logical), ret))
            }
            Codec::Json => Some((self.json_load(), Ty::Untyped)),
            Codec::Encrypted(opts) => {
                let ret = super::model_to_library::ty_of_column_slot(self.col);
                Some((self.encrypted_load(opts), ret))
            }
        }
    }

    /// `[]` / `read_attribute`, when it is not the storage ivar.
    /// Timestamps stay on stored text; `date`, JSON, and encrypted columns
    /// return the coerced value.
    pub fn index_read(&self) -> Option<Expr> {
        match self.codec? {
            Codec::Temporal { logical } if logical.index_reads_logical() => Some(self.temporal_reader(logical)),
            Codec::Json => Some(self.json_load()),
            Codec::Encrypted(opts) => Some(self.encrypted_load(opts)),
            Codec::Temporal { .. } => None,
        }
    }

    /// [`Self::index_read`] for the Ruby family, where `record[:created_at]` is the Time its reader answers. Not on the
    /// strict targets: their `[]` and its callers hold the stored text.
    pub fn ruby_index_read(&self) -> Option<Expr> {
        match self.codec {
            Some(Codec::Temporal { logical: Logical::Time }) => {
                let read = self.temporal_reader(Logical::Time);
                let ty = read.ty.clone().unwrap_or(Ty::Untyped);
                // In the app's zone, as the reader presents it.
                Some(active_support(Span::synthetic(), "present_db", vec![read], ty))
            }
            _ => self.index_read(),
        }
    }

    /// `attributes` decodes JSON and decrypts encrypted columns. Date and
    /// timestamp entries stay stored text. An interval entry is the duration
    /// Rails casts into the hash.
    pub fn attributes_read(&self) -> Option<Expr> {
        match self.codec? {
            // Not the record's held value: `attributes` is the baseline dirty tracking compares against.
            Codec::Json => Some(self.json_load_detached()),
            Codec::Encrypted(opts) => Some(self.encrypted_load(opts)),
            Codec::Temporal { logical } if logical.attributes_read_logical() => {
                Some(self.temporal_reader(logical))
            }
            Codec::Temporal { .. } => None,
        }
    }

    /// Parameter and stored-text types of the public temporal writer.
    pub fn temporal_writer_types(&self) -> Option<(Ty, Ty)> {
        let Codec::Temporal { logical, .. } = self.codec? else {
            return None;
        };
        let stored = logical.stored_ty();
        // Not `Time`: the ruby family's writer is handed a form's String too, which Spinel refuses for a parameter typed so.
        let logical = if matches!(logical, Logical::Clock) { Ty::Untyped } else { logical.ty() };
        if self.col.nullable {
            Some((
                if logical == Ty::Untyped { logical } else { Ty::Union { variants: vec![logical, Ty::Nil].into() } },
                Ty::Union { variants: vec![stored, Ty::Nil].into() },
            ))
        } else {
            Some((logical, stored))
        }
    }

    /// `ActiveSupport.format_db_*` over `value`, typed `stored_ty`.
    /// The public writer passes its parameter; it is already the
    /// logical type. Constructor, `[]=`, and `update` cast first.
    pub fn format_temporal(&self, value: Expr, stored_ty: Ty) -> Option<Expr> {
        let Codec::Temporal { logical, .. } = self.codec? else {
            return None;
        };
        Some(active_support(value.span, logical.format(), vec![value], stored_ty))
    }

    /// Format a value that is still an untyped bag element. The cast
    /// targets the native type; the stored result is `String` (the
    /// callers that need `String | nil` use [`Self::format_temporal`]).
    pub fn format_cast(&self, value: Expr) -> Option<Expr> {
        let Codec::Temporal { logical, .. } = self.codec? else {
            return None;
        };
        let cast = Expr::new(
            value.span,
            ExprNode::Cast { value, target_ty: logical.ty() },
        );
        Some(active_support(cast.span, logical.format(), vec![cast], logical.stored_ty()))
    }

    /// `RoundhouseJsonColumn.dump` (an hstore's `cast_hstore`), typed as the string slot. `None` for every
    /// other column, including temporal — those format instead.
    pub fn json_dump(&self, value: Expr) -> Option<Expr> {
        if !self.is_json() {
            return None;
        }
        let slot_ty = super::model_to_library::ty_of_column_slot(self.col);
        let wrap_encrypt = |span: Span, dumped: Expr| -> Expr {
            match self.encrypted {
                Some(opts) => encrypt_column_call(span, dumped, opts, slot_ty.clone()),
                None => dumped,
            }
        };
        if let Some(coded) = &self.coded {
            // `dump_coded(…).tap { @__<col>_assigned = true; @__<col>_held = nil }`: once the coder has written the
            // value (a raise leaves the record as it was), a new record given one, nil too, no longer takes its
            // `default:`, and the next read loads what was written, whatever the held value was
            let mark = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: assigned_name(self.col) }, value: with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Bool { value: true } }), Ty::Bool) }),
                Ty::Bool,
            );
            let drop = self.json_held_reset().expect("a coded column is JSON-held");
            let block = Expr::new(
                Span::synthetic(),
                ExprNode::Lambda {
                    extra_params: Vec::new(),
                    rest_param: None,
                    params: Vec::new(),
                    block_param: None,
                    block_locals: Vec::new(),
                    body: with_ty(Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![mark, drop] }), Ty::Nil),
                    block_style: crate::expr::BlockStyle::Brace,
                },
            );
            let span = value.span;
            let dump = wrap_encrypt(span, json_column(span, "dump_coded", vec![coder_ref(coded), value], slot_ty.clone()));
            return Some(with_ty(
                Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(dump), method: Symbol::from("tap"), args: Vec::new(), block: Some(block), parenthesized: false }),
                slot_ty,
            ));
        }
        let span = value.span;
        let dump = if self.hstore { "cast_hstore".to_string() } else { self.json_method("dump") };
        Some(wrap_encrypt(span, json_column(span, &dump, vec![value], slot_ty.clone())))
    }

    /// `ActiveRecord::Encryption.encrypt_column`, typed as the string slot.
    /// `None` for every column that is not declared with `encrypts`.
    pub fn encrypt_value(&self, value: Expr) -> Option<Expr> {
        let Codec::Encrypted(opts) = self.codec? else {
            return None;
        };
        let slot_ty = super::model_to_library::ty_of_column_slot(self.col);
        Some(encrypt_column_call(value.span, value, opts, slot_ty))
    }

    /// Method hydration calls. JSON skips `dump`, encrypted columns skip
    /// `encrypt_column`. A temporal column writes `<col>_raw=` even when the
    /// model defines `<col>=`. A scalar whose model defines the writer goes
    /// through `_write_<col>_raw` so the model's method is not the load path.
    /// Enum columns are decided before this and never reach it.
    pub fn hydration_method(&self, model_defines_writer: bool) -> Symbol {
        match self.codec {
            Some(Codec::Json) => json_hydration_method(self.col),
            Some(Codec::Encrypted(_)) => encrypted_hydration_method(self.col),
            Some(Codec::Temporal { .. }) => Symbol::from(format!("{}=", self.storage_name().as_str())),
            None if model_defines_writer => {
                Symbol::from(format!("_write_{}_raw", self.col.name.as_str()))
            }
            None => Symbol::from(format!("{}=", self.col.name.as_str())),
        }
    }

    fn encrypted_load(&self, opts: super::encrypts::EncryptedOpts) -> Expr {
        let slot_ty = super::model_to_library::ty_of_column_slot(self.col);
        let det = with_ty(
            Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Bool { value: opts.deterministic } }),
            Ty::Bool,
        );
        let support_unencrypted = match opts.support_unencrypted_data {
            Some(b) => with_ty(
                Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Bool { value: b } }),
                Ty::Bool,
            ),
            None => with_ty(
                Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil }),
                Ty::Nil,
            ),
        };
        ar_encryption(
            Span::synthetic(),
            "decrypt_column",
            vec![self.stored(), det, support_unencrypted],
            slot_ty,
        )
    }

    fn temporal_reader(&self, logical: Logical) -> Expr {
        let ivar = with_ty(
            Expr::new(Span::synthetic(), ExprNode::Ivar { name: self.storage_name() }),
            logical.stored_ty(),
        );
        let ret = Ty::Union { variants: vec![logical.ty(), Ty::Nil].into() };
        active_support(Span::synthetic(), logical.parse(), vec![ivar], ret)
    }

    fn stored(&self) -> Expr {
        with_ty(
            Expr::new(Span::synthetic(), ExprNode::Ivar { name: self.storage_name() }),
            super::model_to_library::ty_of_column_slot(self.col),
        )
    }

    fn held(&self) -> Expr {
        with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar { name: held_name(self.col) }), Ty::Union { variants: vec![held_ty(), Ty::Nil].into() })
    }

    fn enc_key_name(&self) -> Symbol {
        Symbol::from(format!("__enc_key_{}", self.col.name.as_str()))
    }

    fn enc_plain_name(&self) -> Symbol {
        Symbol::from(format!("__enc_plain_{}", self.col.name.as_str()))
    }

    fn enc_key_ivar(&self) -> Expr {
        let slot_ty = super::model_to_library::ty_of_column_slot(self.col);
        with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar { name: self.enc_key_name() }), slot_ty)
    }

    fn enc_plain_ivar(&self) -> Expr {
        let slot_ty = super::model_to_library::ty_of_column_slot(self.col);
        with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar { name: self.enc_plain_name() }), slot_ty)
    }

    fn enc_key_matches(&self) -> Expr {
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self.enc_key_ivar()),
                    method: Symbol::from("equal?"),
                    args: vec![self.stored()],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Bool,
        )
    }

    fn stored_json(&self) -> Expr {
        match self.encrypted {
            Some(opts) => self.encrypted_load(opts),
            None => self.stored(),
        }
    }

    fn json_load_detached(&self) -> Expr {
        if let Some(coded) = &self.coded {
            return json_column(Span::synthetic(), "load_coded", vec![coder_ref(coded), self.stored_json()], Ty::Untyped);
        }
        json_column(Span::synthetic(), &self.json_method("load"), vec![self.stored_json()], Ty::Untyped)
    }

    /// The record's held value: `(@__<col>_held = RoundhouseJsonColumn.hold(@<col>, @__<col>_held)).value`, so each read
    /// answers the object an earlier one did while the stored text stays the one it was decoded from.
    /// When `encrypts` also applies, cache the decrypted JSON string keyed by `@<col>` object identity so repeated reads
    /// and `json_settle` preserve `Held#from.equal?(serialized)` for in-place mutations.
    fn json_load(&self) -> Expr {
        let slot_ty = super::model_to_library::ty_of_column_slot(self.col);
        let (prelude, json_src) = if let Some(opts) = self.encrypted {
            let dec_name = Symbol::from(format!("__enc_dec_{}", self.col.name.as_str()));
            let dec_var = || with_ty(Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: dec_name.clone() }), slot_ty.clone());
            let refresh = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Seq {
                        exprs: vec![
                            with_ty(
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: dec_name.clone() }, value: self.encrypted_load(opts) },
                                ),
                                slot_ty.clone(),
                            ),
                            with_ty(
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Assign { target: LValue::Ivar { name: self.enc_plain_name() }, value: dec_var() },
                                ),
                                slot_ty.clone(),
                            ),
                            with_ty(
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Assign { target: LValue::Ivar { name: self.enc_key_name() }, value: self.stored() },
                                ),
                                slot_ty.clone(),
                            ),
                        ],
                    },
                ),
                slot_ty,
            );
            let sync = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: self.enc_key_matches(),
                        then_branch: with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil }), Ty::Nil),
                        else_branch: refresh,
                    },
                ),
                Ty::Nil,
            );
            (Some(sync), self.enc_plain_ivar())
        } else {
            (None, self.stored())
        };
        let held = match &self.coded {
            Some(coded) => {
                let mut args = vec![coder_ref(coded), json_src, self.held()];
                args.extend(coded_default_args(coded, self.col));
                json_column(Span::synthetic(), "hold_coded", args, held_ty())
            }
            None => {
                json_column(Span::synthetic(), &self.json_method("hold"), vec![json_src, self.held()], held_ty())
            }
        };
        let assign = with_ty(
            Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: held_name(self.col) }, value: held }),
            held_ty(),
        );
        let read = with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar { name: held_name(self.col) }), held_ty());
        let value = with_ty(
            Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(read), method: Symbol::from("value"), args: Vec::new(), block: None, parenthesized: false }),
            Ty::Untyped,
        );
        let mut exprs = Vec::with_capacity(3);
        if let Some(sync) = prelude {
            exprs.push(sync);
        }
        exprs.push(assign);
        exprs.push(value);
        with_ty(Expr::new(Span::synthetic(), ExprNode::Seq { exprs }), Ty::Untyped)
    }

    /// `@__<col>_held = nil`, for a reload: the row's NULL is the same `nil` the held value was decoded from, so the
    /// text alone does not tell a reloaded column from one a change in place was made over. `None` for a column not JSON.
    pub fn json_held_reset(&self) -> Option<Expr> {
        if !self.is_json() {
            return None;
        }
        let nil = || with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil }), Ty::Nil);
        let reset_held = with_ty(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: held_name(self.col) }, value: nil() }), Ty::Nil);
        if self.encrypted.is_some() {
            let reset_key = with_ty(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: self.enc_key_name() }, value: nil() }), Ty::Nil);
            let reset_plain = with_ty(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: self.enc_plain_name() }, value: nil() }), Ty::Nil);
            return Some(with_ty(Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![reset_held, reset_key, reset_plain] }), Ty::Nil));
        }
        Some(reset_held)
    }

    /// `@__<col>_held = RoundhouseJsonColumn.dup_held(@__<col>_held)`, for a record's `dup`: the copy starts at the
    /// source's value, unsaved changes made in place included, and holds its own. `None` for a column not JSON.
    pub fn json_held_dup(&self) -> Option<Expr> {
        if !self.is_json() {
            return None;
        }
        let ty = Ty::Union { variants: vec![held_ty(), Ty::Nil].into() };
        let value = json_column(Span::synthetic(), "dup_held", vec![self.held()], ty.clone());
        Some(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: held_name(self.col) }, value }), ty))
    }

    /// `@__<col>_held = RoundhouseJsonColumn.reread_hstore(@<col>, @__<col>_held)`, for a saved hstore column: a value set
    /// in place that the row holds as another (`false` as "false") is read anew. `None` for any other column.
    pub fn hstore_reread(&self) -> Option<Expr> {
        if !self.hstore || self.encrypted.is_some() {
            return None;
        }
        let ty = Ty::Union { variants: vec![held_ty(), Ty::Nil].into() };
        let value = json_column(Span::synthetic(), "reread_hstore", vec![self.stored(), self.held()], ty.clone());
        Some(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: held_name(self.col) }, value }), ty))
    }

    /// `@<col> = RoundhouseJsonColumn.settle(@<col>, @__<col>_held)`: a change made in place on the held value becomes
    /// the stored text, as Rails' `changed_in_place?` makes it the attribute's change. `None` for a column not JSON.
    pub fn json_settle(&self) -> Option<Expr> {
        if !self.is_json() {
            return None;
        }
        let slot_ty = super::model_to_library::ty_of_column_slot(self.col);
        if let Some(opts) = self.encrypted {
            let set_name = Symbol::from(format!("__enc_set_{}", self.col.name.as_str()));
            let set_var = || with_ty(Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: set_name.clone() }), slot_ty.clone());
            let settled_expr = if let Some(coded) = &self.coded {
                let mut args = vec![coder_ref(coded), self.enc_plain_ivar(), self.held()];
                args.extend(coded_default_args(coded, self.col));
                json_column(Span::synthetic(), "settle_coded", args, slot_ty.clone())
            } else {
                json_column(Span::synthetic(), &self.settle_method(), vec![self.enc_plain_ivar(), self.held()], slot_ty.clone())
            };
            let bind_set = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: set_name.clone() }, value: settled_expr }),
                slot_ty.clone(),
            );
            let changed = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(set_var()),
                        method: Symbol::from("!="),
                        args: vec![self.enc_plain_ivar()],
                        block: None,
                        parenthesized: false,
                    },
                ),
                Ty::Bool,
            );
            let reencrypt = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Seq {
                        exprs: vec![
                            with_ty(
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Assign {
                                        target: LValue::Ivar { name: self.storage_name() },
                                        value: encrypt_column_call(Span::synthetic(), set_var(), opts, slot_ty.clone()),
                                    },
                                ),
                                slot_ty.clone(),
                            ),
                            with_ty(
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Assign { target: LValue::Ivar { name: self.enc_key_name() }, value: self.stored() },
                                ),
                                slot_ty.clone(),
                            ),
                            with_ty(
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Assign { target: LValue::Ivar { name: self.enc_plain_name() }, value: set_var() },
                                ),
                                slot_ty.clone(),
                            ),
                        ],
                    },
                ),
                slot_ty,
            );
            let inner = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Seq {
                        exprs: vec![
                            bind_set,
                            with_ty(
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::If {
                                        cond: changed,
                                        then_branch: reencrypt,
                                        else_branch: with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil }), Ty::Nil),
                                    },
                                ),
                                Ty::Nil,
                            ),
                        ],
                    },
                ),
                Ty::Nil,
            );
            return Some(with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: self.enc_key_matches(),
                        then_branch: inner,
                        else_branch: with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil }), Ty::Nil),
                    },
                ),
                Ty::Nil,
            ));
        }
        if let Some(coded) = &self.coded {
            let mut args = vec![coder_ref(coded), self.stored(), self.held()];
            args.extend(coded_default_args(coded, self.col));
            let settled = json_column(Span::synthetic(), "settle_coded", args, slot_ty.clone());
            return Some(with_ty(
                Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: self.storage_name() }, value: settled }),
                slot_ty,
            ));
        }
        let settled = json_column(Span::synthetic(), &self.settle_method(), vec![self.stored(), self.held()], slot_ty.clone());
        Some(with_ty(
            Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: self.storage_name() }, value: settled }),
            slot_ty,
        ))
    }
}

/// The text an hstore column stores for these pairs, in their order: Rails' `OID::Hstore#serialize`.
pub(crate) fn hstore_text(pairs: impl IntoIterator<Item = (String, Option<String>)>) -> String {
    let quoted = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let pairs: Vec<String> = pairs
        .into_iter()
        .map(|(key, value)| format!("{}=>{}", quoted(&key), value.map_or("NULL".to_string(), |text| quoted(&text))))
        .collect();
    pairs.join(", ")
}

/// Whether the runtime's `load_hstore` reads the text: what PostgreSQL prints, not all it accepts (`a=>1`, `"a"=>"1","b"=>"2"`,
/// a key given twice, of which it keeps one).
pub(crate) fn hstore_reads(text: &str) -> bool {
    /// What follows the quoted text at the start of `rest`.
    fn quoted(rest: &str) -> Option<&str> {
        let body = rest.strip_prefix('"')?;
        let mut chars = body.char_indices();
        while let Some((at, c)) = chars.next() {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => return Some(&body[at + 1..]),
                _ => {}
            }
        }
        None
    }
    // (`"\a"` is the key `a`)
    let unescaped = |quoted: &str| {
        let mut chars = quoted[1..quoted.len() - 1].chars();
        std::iter::from_fn(|| chars.next().and_then(|c| if c == '\\' { chars.next() } else { Some(c) })).collect::<String>()
    };
    let mut rest = text;
    let mut keys = Vec::new();
    while !rest.is_empty() {
        let Some(after) = quoted(rest) else { return false };
        let key = unescaped(&rest[..rest.len() - after.len()]);
        if keys.contains(&key) {
            return false;
        }
        keys.push(key);
        let Some(value) = after.strip_prefix("=>") else { return false };
        let Some(after) = value.strip_prefix("NULL").or_else(|| quoted(value)) else { return false };
        rest = match after.strip_prefix(", ") {
            Some(next) if !next.is_empty() => next,
            None if after.is_empty() => after,
            _ => return false,
        };
    }
    true
}

/// Set by a coded column's writer: a new record given a value no longer takes its `default:`.
fn assigned_name(col: &Column) -> Symbol {
    Symbol::from(format!("__{}_assigned", col.name.as_str()))
}

/// Not an attribute of the record's: a name no column or method takes.
fn held_name(col: &Column) -> Symbol {
    Symbol::from(format!("__{}_held", col.name.as_str()))
}

fn held_ty() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("RoundhouseJsonColumn::Held")), args: vec![].into() }
}

/// Hydration writer for a JSON column: stored text, no `RoundhouseJsonColumn.dump`.
pub fn json_hydration_method(col: &Column) -> Symbol {
    Symbol::from(format!("_write_{}_json_raw", col.name.as_str()))
}

/// Hydration writer for an encrypted column: stored ciphertext, no re-encryption.
pub fn encrypted_hydration_method(col: &Column) -> Symbol {
    Symbol::from(format!("_write_{}_encrypted_raw", col.name.as_str()))
}

/// `ActiveRecord::Encryption.encrypt_column(value, deterministic, downcase, compress, compression_threshold)`
pub(crate) fn encrypt_column_call(
    span: Span,
    value: Expr,
    opts: super::encrypts::EncryptedOpts,
    ty: Ty,
) -> Expr {
    let lit_bool = |b| with_ty(Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Bool { value: b } }), Ty::Bool);
    let lit_int = |n| with_ty(Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Int { value: n } }), Ty::Int);
    ar_encryption(
        span,
        "encrypt_column",
        vec![
            value,
            lit_bool(opts.deterministic),
            lit_bool(opts.downcase),
            lit_bool(opts.compress),
            lit_int(opts.compression_threshold),
        ],
        ty,
    )
}

/// `ActiveRecord::Encryption.encrypt_query_values(value, downcase, compress, compression_threshold, support_unencrypted)`
pub(crate) fn encrypt_query_values_call(
    span: Span,
    value: Expr,
    opts: super::encrypts::EncryptedOpts,
) -> Expr {
    let lit_bool = |b| with_ty(Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Bool { value: b } }), Ty::Bool);
    let lit_int = |n| with_ty(Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Int { value: n } }), Ty::Int);
    let support_unencrypted = match opts.support_unencrypted_data {
        Some(b) => lit_bool(b),
        None => with_ty(Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil }), Ty::Nil),
    };
    ar_encryption(
        span,
        "encrypt_query_values",
        vec![
            value,
            lit_bool(opts.downcase),
            lit_bool(opts.compress),
            lit_int(opts.compression_threshold),
            support_unencrypted,
        ],
        Ty::Array { elem: Ty::Str.into() },
    )
}

fn ar_encryption(span: Span, method: &str, args: Vec<Expr>, ty: Ty) -> Expr {
    with_ty(
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    span,
                    ExprNode::Const {
                        path: vec![Symbol::from("ActiveRecord"), Symbol::from("Encryption")],
                    },
                )),
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        ty,
    )
}

/// The ivar a column is stored in. Temporal text lives at `<col>_raw`,
/// and so does a column held nilable for its presence check
/// (`Column::unset_until_assigned`), whose reader answers another type
/// than its slot: a target that folds a reader into its stored property
/// (Swift) keeps the two apart. Every other column, including JSON,
/// uses its own name.
pub fn storage_name(col: &Column) -> Symbol {
    if temporal_codec(&col.col_type).is_some() || col.unset_until_assigned {
        Symbol::from(format!("{}_raw", col.name.as_str()))
    } else {
        col.name.clone()
    }
}

/// `(logical type, parser, formatter)` from the column type alone.
pub fn temporal_seam(col: &Column) -> Option<(Ty, &'static str, &'static str)> {
    let Codec::Temporal { logical, .. } = temporal_codec(&col.col_type)? else {
        return None;
    };
    Some((logical.ty(), logical.parse(), logical.format()))
}

/// Rewrite an Arel runtime value for a temporal or JSON column.
///
/// A native Date or Time is formatted with the formatter that matches
/// the *value*, so a timestamp column can still carry a Date. A String
/// already holds SQL text and is left alone. JSON is already text at
/// this boundary. `None` means the column is neither, and the caller
/// keeps its own numeric conversion.
pub fn serialize_arel_value(expr: &Expr, column: &ColumnType, nullable: bool) -> Option<Expr> {
    if matches!(column, ColumnType::Json | ColumnType::Jsonb | ColumnType::Hstore) {
        return Some(expr.clone());
    }
    let Codec::Temporal { logical } = temporal_codec(column)? else {
        return None;
    };
    // Interval text is not yet the stored seconds: `PT1H` and `01:00:00`
    // both have to become `3600`. `format_db_interval` leaves a stored
    // count unchanged. A date or time string is already SQL text.
    if matches!(logical, Logical::Date | Logical::Time) {
        let method = match expr.ty.as_ref().map(Ty::peel_nilable) {
            Some(Ty::Time) => "format_db_time",
            Some(Ty::Date) => "format_db_date",
            // App RBS signatures may still spell the native type as a root
            // class; nominal namespaced classes are not Time.
            Some(Ty::Class { id, args }) if args.is_empty() && id.0.as_str() == "Time" => "format_db_time",
            Some(Ty::Class { id, args }) if args.is_empty() && id.0.as_str() == "Date" => "format_db_date",
            _ => return Some(expr.clone()),
        };
        let text_ty = if nullable {
            Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }
        } else {
            Ty::Str
        };
        return Some(active_support(expr.span, method, vec![expr.clone()], text_ty));
    }
    let stored = logical.stored_ty();
    let stored = if nullable {
        Ty::Union { variants: vec![stored, Ty::Nil].into() }
    } else {
        stored
    };
    Some(active_support(expr.span, logical.format(), vec![expr.clone()], stored))
}

/// A temporal column keeps its native seam even if `serialize` also
/// names it. The reader already preferred `parse_db_*`; letting JSON
/// win would drop `<col>=` and the raw reader.
fn codec_for(col_type: &ColumnType, generic_json: bool) -> Option<Codec> {
    if let Some(temporal) = temporal_codec(col_type) {
        Some(temporal)
    } else if generic_json {
        Some(Codec::Json)
    } else {
        None
    }
}

fn temporal_codec(col_type: &ColumnType) -> Option<Codec> {
    match col_type {
        ColumnType::Date => Some(Codec::Temporal { logical: Logical::Date }),
        ColumnType::DateTime | ColumnType::Time => Some(Codec::Temporal { logical: Logical::Time }),
        ColumnType::Clock => Some(Codec::Temporal { logical: Logical::Clock }),
        ColumnType::Interval => Some(Codec::Temporal { logical: Logical::Duration }),
        _ => None,
    }
}

fn is_generic_json(col: &Column, model: &Model) -> bool {
    if super::serialize::json_serialize_columns(model).contains(&col.name)
        || super::serialize::coded_serialize_decls(model).iter().any(|d| d.column == col.name)
    {
        return true;
    }
    matches!(col.col_type, ColumnType::Json | ColumnType::Jsonb | ColumnType::Hstore)
        && !super::has_json::has_json_decls(&model.body).iter().any(|decl| decl.column == col.name)
}

fn active_support(span: Span, method: &str, args: Vec<Expr>, ty: Ty) -> Expr {
    with_ty(
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] })),
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        ty,
    )
}

/// `new_record? && !@__<col>_assigned, <default>, <has default>`: a new record's NULL, unless something was assigned,
/// is the declaration's `default:` (a Proc's, called),
/// which the runtime casts through the coder; a loaded record's is the coder's own.
fn coded_default_args(coded: &super::serialize::CodedSerializeDecl, col: &Column) -> Vec<Expr> {
    let new_record = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Send { recv: None, method: Symbol::from("new_record?"), args: Vec::new(), block: None, parenthesized: false }),
        Ty::Bool,
    );
    let assigned = with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar { name: assigned_name(col) }), Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() });
    let unassigned = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(assigned), method: Symbol::from("!"), args: Vec::new(), block: None, parenthesized: false }),
        Ty::Bool,
    );
    let fresh = with_ty(
        Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: Default::default(), left: new_record, right: unassigned }),
        Ty::Bool,
    );
    let lit = |value: crate::expr::Literal, ty: Ty| with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value }), ty);
    // (a Proc goes as it is, called by the runtime only where the default is taken)
    let is_proc = coded.default.as_ref().is_some_and(|d| super::serialize::proc_lambda(d).is_some());
    let default = coded.default.clone().unwrap_or_else(|| lit(crate::expr::Literal::Nil, Ty::Nil));
    let has_default = lit(crate::expr::Literal::Bool { value: coded.default.is_some() }, Ty::Bool);
    let is_proc = lit(crate::expr::Literal::Bool { value: is_proc }, Ty::Bool);
    vec![fresh, default, has_default, is_proc]
}

/// The coder class a coded `serialize` names, as written.
fn coder_ref(coded: &super::serialize::CodedSerializeDecl) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Const { path: coded.coder.clone() })
}

fn json_column(span: Span, method: &str, args: Vec<Expr>, ty: Ty) -> Expr {
    with_ty(
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("RoundhouseJsonColumn")] })),
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        ty,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Column;

    fn col(name: &str, col_type: ColumnType) -> Column {
        Column {
            name: Symbol::from(name),
            col_type,
            nullable: true,
            default: None,
            default_expression: None,
            legacy_default_persistence: false,
            nil_until_saved: false,
            enum_input_kept: false,
            in_database: None,
            integer_limit: None,
            primary_key: false,
            generated: None,
            generated_text_compatible: None,
            generated_int4_compatible: None,
            array: false,
            array_stored: false,
            unset_until_assigned: false,
            collated: false,
        }
    }

    #[test]
    fn temporal_and_json_share_text_storage_decisions() {
        let reviewed = col("reviewed_at", ColumnType::DateTime);
        let published = col("published_on", ColumnType::Date);
        let metadata = col("metadata", ColumnType::Json);
        let title = col("title", ColumnType::Text);

        assert_eq!(storage_name(&reviewed).as_str(), "reviewed_at_raw");
        assert_eq!(storage_name(&published).as_str(), "published_on_raw");
        assert_eq!(storage_name(&metadata).as_str(), "metadata");

        let (ty, parse, format) = temporal_seam(&reviewed).unwrap();
        assert_eq!(ty, Ty::Time);
        assert_eq!(parse, "parse_db_time");
        assert_eq!(format, "format_db_time");
        let (ty, parse, format) = temporal_seam(&published).unwrap();
        assert_eq!(ty, Ty::Date);
        assert_eq!(parse, "parse_db_date");
        assert_eq!(format, "format_db_date");
        assert!(temporal_seam(&metadata).is_none());
        assert!(temporal_seam(&title).is_none());
    }

    #[test]
    fn date_index_reads_the_native_value_and_timestamps_read_storage() {
        let date = temporal_codec(&ColumnType::Date).unwrap();
        let stamp = temporal_codec(&ColumnType::DateTime).unwrap();
        let time = temporal_codec(&ColumnType::Time).unwrap();
        assert!(matches!(date, Codec::Temporal { logical: Logical::Date }));
        assert!(Logical::Date.index_reads_logical());
        assert!(!Logical::Date.attributes_read_logical());
        assert!(matches!(stamp, Codec::Temporal { logical: Logical::Time }));
        assert!(matches!(time, Codec::Temporal { logical: Logical::Time }));
        assert!(!Logical::Time.index_reads_logical());
        assert!(!Logical::Time.attributes_read_logical());
        let interval = temporal_codec(&ColumnType::Interval).unwrap();
        assert!(matches!(interval, Codec::Temporal { logical: Logical::Duration }));
        assert!(Logical::Duration.index_reads_logical());
        assert!(Logical::Duration.attributes_read_logical());
        assert_eq!(Logical::Duration.stored_ty(), Ty::Int);
    }

    #[test]
    fn hstore_text_is_read_only_as_postgresql_prints_it() {
        for text in ["", r#""a"=>"1""#, r#""a"=>"1", "b"=>NULL"#, r#""q\"\\"=>"x, \"y\"=>z", "ř"=>" ""#] {
            assert!(hstore_reads(text), "{text}");
        }
        for text in ["a=>1", "nonsense", r#""a"=>"1","b"=>"2""#, r#""a" => "1""#, r#""a"=>"1"#, r#""a"=>null"#, r#""a""#, r#""a"=>"1", "a"=>"2""#, r#""\a"=>"1", "a"=>"2""#] {
            assert!(!hstore_reads(text), "{text}");
        }
        let written = hstore_text([("z".to_string(), Some("\"\\".to_string())), ("a".to_string(), None)]);
        assert_eq!(written, r#""z"=>"\"\\", "a"=>NULL"#);
        assert!(hstore_reads(&written));
    }

    #[test]
    fn a_temporal_column_stays_temporal_when_serialize_also_names_it() {
        let codec = codec_for(&ColumnType::DateTime, true).unwrap();
        assert!(matches!(codec, Codec::Temporal { logical: Logical::Time, .. }));
        assert!(matches!(codec_for(&ColumnType::Text, true), Some(Codec::Json)));
        assert!(codec_for(&ColumnType::Text, false).is_none());
    }
}
