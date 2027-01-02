//! The Rails-shaped layer above `expr`: Model, Controller, View,
//! RouteTable, Fixture, TestModule and their body items — the boundary
//! where "Ruby code" ends and "Rails application shape" begins. Ingest
//! classifies each source file into one of these; analyze and the
//! lowerers rewrite them toward `LibraryClass` / `LibraryFunction`,
//! the target-neutral lowered contract every emitter consumes.
//! Recognized DSL calls become typed variants, and anything else lands
//! in an `Unknown` / `LibraryClass::calls` fallback — that fallback is the
//! whole reason the body-item enums exist, since without it the Ruby
//! emitter silently drops every unrecognized source line.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol, TableRef};
use crate::span::Span;
use crate::ty::{FnTy, Row, Ty};

/// The `ActiveModel` modules that bring `valid?`/`errors`: a class with no
/// superclass that includes one is a tableless model. (`Model` is `API` and
/// attribute readers by name, and `API` includes `Validations`.)
pub(crate) const ACTIVE_MODEL_VALIDATIONS: &[&str] = &["Validations", "Model", "API"];

/// Those that bring the attribute-hash constructor too.
pub(crate) const ACTIVE_MODEL_CONSTRUCTOR: &[&str] = &["Model", "API"];

/// A source comment preserved through the pipeline. We inline comments
/// on the owning IR node (`leading_comments` / `trailing_comment` fields)
/// rather than keep a side-table keyed by node identity the way ruby2js
/// does — our IR isn't identity-stable across transforms.
///
/// `text` is the full original including the leading `#` (line form) or
/// `=begin` / `=end` markers (block form). Emitters translate to the
/// target's native comment syntax when needed; the IR stays source-native.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    pub text: String,
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub span: Span,
}

// Models ----------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelectAlias {
    pub name: Symbol,
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub span: Span,
    // A flag rather than dropping the alias: a declared `attribute` of that name still takes the selected value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_method: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub name: ClassId,
    /// `None` only for anonymous/top-level classes we haven't resolved;
    /// real Rails models always inherit from `ApplicationRecord` (or
    /// `ActiveRecord::Base` for `ApplicationRecord` itself). Needed so
    /// the Ruby emitter reproduces the source's superclass verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ClassId>,
    /// Span of the superclass constant path (`< ActionController::RoutingError`),
    /// when the parent was a source Const. Synthetic when the parent was
    /// synthesized or absent — the ruby-family availability gate skips
    /// synthetic loci.
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub parent_span: Span,
    pub table: TableRef,
    /// The column named by `self.primary_key = "…"`, when the model
    /// overrides Rails' `id` default. `None` means `id`.
    ///
    /// Recorded rather than re-derived from the schema, because the two
    /// genuinely disagree: `create_table` still gives the table an `id`
    /// column marked `primary_key: true`, and only this declaration says
    /// that the identity the app treats as unique — and therefore the
    /// conflict target an `upsert` must name — is a different column.
    /// lobsters' `Keystore` is the case in hand: PK `key`, plus an `id`
    /// column it validates by hand precisely because it is no longer the
    /// key ([[feedback_self_describing_ir]]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_key: Option<Symbol>,
    pub attributes: Row,
    /// Source-ordered class body. The Ruby emitter re-emits entries in
    /// order, so the preserved sequence is what determines byte-for-byte
    /// round-trip. Filter via the accessors (`associations()`,
    /// `validations()`, …) when the specialized view is what you want.
    pub body: Vec<ModelBodyItem>,
    /// Span of the `class … end` declaration in the model source. The
    /// file-grain fallback for synthesized method bodies whose inputs
    /// carry no finer span (schema-derived accessors, adapter
    /// primitives, `dom_prefix`).
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub span: Span,
    /// `enum` columns: label → the value the column actually stores
    /// (`status` → [("active", 0), ("deactivated", 1), …]). The
    /// declaration itself expands at ingest into scopes/predicates/bang
    /// writers, which need no runtime enum type; this table is what
    /// remains of it, and it's the only thing that can tell a
    /// hand-written `where(role: :bot)` which integer `:bot` means
    /// ([[feedback_self_describing_ir]]). Includes columns declared in
    /// an included concern, folded in by the concern splice.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub enums: IndexMap<Symbol, Vec<(String, crate::expr::Literal)>>,

    /// `enum :status, …, default: :active` — the stored value an unset
    /// attribute starts at, which Rails prefers over the column default.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub enum_defaults: IndexMap<Symbol, crate::expr::Literal>,

    /// `enum :status, …, validate: true` (Rails 7.1): the columns whose
    /// writer keeps an unknown value for the enum's inclusion validation
    /// to reject, instead of raising ArgumentError.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_validated: Vec<Symbol>,

    /// The columns CarrierWave's `mount_uploader` holds an uploader in, stamped by `lower::mount_uploader` as it writes
    /// their methods, a superclass's mounts included: each takes the file it is given, not a String. Empty before that pass, and on a target it does
    /// not run for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounted_uploaders: Vec<Symbol>,

    /// `attribute :column, default: v` over one of the table's own columns:
    /// the value an unset attribute of a new record starts at, which Rails
    /// prefers over the column default (`ingest::column_attribute_defaults`).
    /// A lambda's body, its implicit `self` already read as this class.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub attribute_defaults: IndexMap<Symbol, crate::expr::Expr>,

    /// The columns a subclass gives a default that is not a literal (`lower::sti_subclass_callbacks`): run at the first
    /// read, which is the model's own method (`lower::model_to_library::late_defaults`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub subclass_late_defaults: std::collections::BTreeSet<Symbol>,

    /// The association a subclass declares with a `dependent:` (`ingest::sti_validations`), and the test its records pass:
    /// the model has it for all, but another's row of the same number is not the record's to destroy.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub dependent_guards: IndexMap<Symbol, crate::expr::Expr>,

    /// `mattr_*` / `cattr_*` seeds lowered into
    /// `LibraryClass::ran` as `@@attr = <expr>`.
    /// Plain (no `default:`) declarations store `nil` so first read
    /// matches Rails' `class_variable_set`. Non-nil `default:` / block
    /// values are also stored here.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub class_attr_defaults: IndexMap<Symbol, crate::expr::Expr>,

    /// Which of the stdlib constants `serialize` reads by name
    /// ([`crate::lower::serialize::SHADOWABLE`]: `JSON`, `YAML`, `Psych`,
    /// `Array`, `Hash`) an enclosing module (via EnumConstants nesting)
    /// defines, or the body nests as a class, module or value class: each
    /// would shadow the bare name in `serialize`'s coder and `type:`
    /// resolution. Fail closed: claim only the rooted `::Name` for one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lexical_shadows: Vec<crate::ident::Symbol>,

    /// Some record of this model is `clone`d (Rails' `ActiveRecord::Core#clone`, whose copy shares the original's
    /// attributes). Stamped by `lower::record_clone` after analysis; the Ruby-family model lowering reads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shares_attributes_with_clones: bool,
    /// activerecord-import's `import` is called on this model (or on one of its STI relatives). Stamped by
    /// `lower::activerecord_import` after analysis; the Ruby-family model lowering reads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported_by_gem: bool,
    /// Rails runs this model's transaction callbacks in reverse declared order: the app's `config.load_defaults` is
    /// before 7.1, or it sets `active_record.run_after_transaction_callbacks_in_order_defined = false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub commit_callbacks_reversed: bool,
    /// This model runs an `after_initialize` callback of an abstract class above it, or one it gives a lambda. Stamped by
    /// `lower::model_to_library::schema::mark_after_initialize`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub runs_after_initialize: bool,
    /// The classes the app keeps quiet with `suppressing_turbo_broadcasts`, stamped after analysis by
    /// `lower::broadcast_calls::suppress`; the lowering of a broadcast asks before it sends for one of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppressed_broadcasts: Vec<ClassId>,

    /// `serialize … coder: Const` paths that resolve to a program class with its own `load` and `dump` (stamped by
    /// `lower::serialize::stamp_singleton_coders` at the end of ingest). Only these are claimed as coder classes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub singleton_coders: Vec<Vec<Symbol>>,

    /// STI subclass class-ids whose rows live in THIS model's table
    /// (stamped by `lower::sti_scope`, which already derives the
    /// subclass->base map for scoping and `becomes!`). Non-empty turns
    /// the synthesized `dom_prefix` into a type-column dispatch, so a
    /// base-hydrated row answers the dom class Rails answers —
    /// `Rooms::Open` rows say `rooms_open`, not `room`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sti_subclass_names: Vec<ClassId>,
    /// The per-column Dirty methods a module the model includes sends (Devise's `DirtyTrackingNewMethods`'
    /// `will_save_change_to_email?`): run on the model, they are its own demand. Also the ones a library class
    /// sends that name one of the model's columns, as on a record it was handed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mixin_sends: Vec<Symbol>,

    // Stamped at ingest, not derived per model: the `select` naming them may sit on another model or class.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub select_aliases: Vec<SelectAlias>,

    /// Spans of the class-body statements another pass answered for: one `ingest::class_macros` refused and reported
    /// itself, a local `ingest::paperclip` wrote out where it was read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused_class_macros: Vec<crate::span::Span>,

    /// Spans of `encrypts` calls in `body` that `lower::encrypts::stamp_declined_encrypts`
    /// declined because the model inherits/extends an app-defined `encrypts` or because a
    /// named column is missing from the table or has an unsupported column type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declined_encrypts: Vec<crate::span::Span>,

    /// The catalog entries this model's messages can reach, its i18n
    /// scope and lookup keys; stamped by `i18n::stamp_models`. Default
    /// (no app locale) answers Rails' own English.
    #[serde(default, skip_serializing_if = "crate::i18n::ModelI18n::is_default")]
    pub i18n: crate::i18n::ModelI18n,
}

impl Model {
    /// The name a constant one of the model's body statements writes has as a class: `Ticket::Outcome`.
    pub fn constant_as_class(&self, item: &ModelBodyItem) -> Option<ClassId> {
        let ModelBodyItem::Unknown { expr, .. } = item else { return None };
        let (constant, _) = crate::class_body::constant_of(expr)?;
        Some(ClassId(Symbol::from(format!("{}::{}", self.name.0.as_str(), constant.as_str()))))
    }

    /// Validation execution order: each prepended callback goes ahead of earlier ones.
    pub fn validation_order(&self) -> impl Iterator<Item = &ModelBodyItem> {
        let prepended = |item: &&ModelBodyItem| matches!(item, ModelBodyItem::Validation { validation, .. } if validation.prepend);
        self.body.iter().filter(prepended).rev().chain(self.body.iter().filter(move |item| !prepended(item)))
    }

    /// Rails' `human_attribute_name(attr)` for this model.
    pub fn human_attribute_name(&self, attr: &str) -> String {
        self.i18n.human_attribute_name(attr)
    }

    /// `errors.full_message(attr, message)` as Rails builds it for this model.
    pub fn full_message(&self, attr: &str, message: &str) -> String {
        self.i18n.full_message(attr, message)
    }

    pub fn associations(&self) -> impl Iterator<Item = &Association> {
        self.spanned_associations().map(|(_, assoc)| assoc)
    }

    // Not `associations()` for `touch:` and `default:`, whose callbacks outlive a replaced declaration in Rails, nor for a check of its block.
    pub fn declared_associations(&self) -> impl Iterator<Item = &Association> {
        self.body.iter().filter_map(|item| match item {
            ModelBodyItem::Association { assoc, .. } => Some(assoc),
            _ => None,
        })
    }

    /// The association on this model, the `through:` model, that
    /// supplies the rows of `through_assoc`. This is Rails'
    /// `source_reflection_names`: the `source:` name when it is given,
    /// and otherwise the singular name, then the name itself. `None`
    /// when no candidate is declared here, or when both are (Rails
    /// raises `AmbiguousSourceReflectionForThroughAssociation`). Never
    /// match the source by class: a model can have two associations to
    /// one class, and each one gives other rows.
    pub fn through_source(&self, through_assoc: &Association) -> Option<&Association> {
        let (Association::HasMany { name, source, .. } | Association::HasOne { name, source, .. }) = through_assoc else {
            return None;
        };
        let mut candidates = match source {
            Some(source) => vec![source.clone()],
            None => vec![Symbol::from(crate::naming::singularize(name.as_str())), name.clone()],
        };
        candidates.dedup();
        // A later declaration of a name replaces an earlier one, as in Rails.
        let found = candidates
            .iter()
            .filter_map(|c| self.associations().filter(|a| a.name() == c).last())
            .collect::<Vec<_>>();
        match found.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }

    /// Like `associations()`, but paired with each declaration's source
    /// span — for lowerers that stamp synthesized methods with the
    /// `has_many`/`belongs_to` line they came from.
    pub fn spanned_associations(&self) -> impl Iterator<Item = (Span, &Association)> {
        self.body.iter().enumerate().filter_map(|(at, item)| match item {
            // Not every declaration of a name: Rails keeps the last one, and a reader, writer or preload of an earlier one asks other rows.
            ModelBodyItem::Association { assoc, .. } if !self.redeclared_after(at, assoc.name()) => Some((item.span(), assoc)),
            _ => None,
        })
    }

    fn redeclared_after(&self, at: usize, name: &Symbol) -> bool {
        self.body[at + 1..].iter().any(|item| matches!(item, ModelBodyItem::Association { assoc, .. } if assoc.name() == name))
    }

    pub fn validations(&self) -> impl Iterator<Item = &Validation> {
        self.body.iter().filter_map(|item| match item {
            ModelBodyItem::Validation { validation, .. } => Some(validation),
            _ => None,
        })
    }

    /// `validations()` paired with each `validates` call's source span.
    pub fn spanned_validations(&self) -> impl Iterator<Item = (Span, &Validation)> {
        self.body.iter().filter_map(|item| match item {
            ModelBodyItem::Validation { validation, .. } => Some((item.span(), validation)),
            _ => None,
        })
    }

    pub fn scopes(&self) -> impl Iterator<Item = &Scope> {
        self.body.iter().filter_map(|item| match item {
            ModelBodyItem::Scope { scope, .. } => Some(scope),
            _ => None,
        })
    }

    pub fn scopes_mut(&mut self) -> impl Iterator<Item = &mut Scope> {
        self.body.iter_mut().filter_map(|item| match item {
            ModelBodyItem::Scope { scope, .. } => Some(scope),
            _ => None,
        })
    }

    pub fn callbacks(&self) -> impl Iterator<Item = &Callback> {
        self.body.iter().filter_map(|item| match item {
            ModelBodyItem::Callback { callback, .. } => Some(callback),
            _ => None,
        })
    }

    pub fn methods(&self) -> impl Iterator<Item = &MethodDef> {
        self.body.iter().filter_map(|item| match item {
            ModelBodyItem::Method { method, .. } => Some(method),
            _ => None,
        })
    }

    pub fn methods_mut(&mut self) -> impl Iterator<Item = &mut MethodDef> {
        self.body.iter_mut().filter_map(|item| match item {
            ModelBodyItem::Method { method, .. } => Some(method),
            _ => None,
        })
    }
}

/// Symbol callbacks have identity: a later registration replaces the earlier
/// one, including its conditions and position. Validator objects do not share
/// this identity. Keep individual symbols so scheduling can prepend each one.
pub(crate) fn replace_validation_callbacks(body: &mut Vec<ModelBodyItem>) {
    let mut registered: Vec<ModelBodyItem> = Vec::with_capacity(body.len());
    for item in std::mem::take(body) {
        let ModelBodyItem::Validation { validation, leading_comments, leading_blank_line, span } = &item else {
            registered.push(item);
            continue;
        };
        if !validation.rules.iter().all(|r| matches!(r, ValidationRule::Custom { .. })) || validation.rules.is_empty() {
            registered.push(item);
            continue;
        }
        for (i, rule) in validation.rules.iter().enumerate() {
            let ValidationRule::Custom { method, .. } = rule else { unreachable!() };
            registered.retain(|previous| !matches!(previous, ModelBodyItem::Validation { validation, .. }
                if validation.rules.iter().any(|r| matches!(r, ValidationRule::Custom { method: old, .. } if old == method))));
            let mut validation = validation.clone();
            validation.attribute = method.clone();
            validation.rules = vec![rule.clone()];
            registered.push(ModelBodyItem::Validation {
                validation,
                leading_comments: if i == 0 { leading_comments.clone() } else { Vec::new() },
                leading_blank_line: i == 0 && *leading_blank_line,
                span: *span,
            });
        }
    }
    *body = registered;
}

/// One statement inside a model's class body, in source order. Known DSL
/// calls (associations, validations, …) become their typed variants;
/// anything else falls through to `Unknown` so it can be re-emitted
/// verbatim. The `Unknown` fallback is the *whole reason* this type
/// exists — without it the Ruby emitter silently drops every
/// unrecognized line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum ModelBodyItem {
    Association {
        assoc: Association,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
        /// Span of the recognized DSL call (`has_many :comments, …`).
        /// The typed variants drop the source `Expr`, so the span rides
        /// the wrapper — synthesized methods inherit it (see
        /// `lower::model_to_library`).
        #[serde(default, skip_serializing_if = "Span::is_synthetic")]
        span: Span,
    },
    Validation {
        validation: Validation,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
        /// Span of the `validates …` call this rule was recognized from.
        #[serde(default, skip_serializing_if = "Span::is_synthetic")]
        span: Span,
    },
    Scope {
        scope: Scope,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    Callback {
        callback: Callback,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
        /// Span of the `before_save :…` call this hook was recognized from.
        #[serde(default, skip_serializing_if = "Span::is_synthetic")]
        span: Span,
    },
    Method {
        method: MethodDef,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    /// Class-body statement whose semantics aren't yet recognized
    /// (`broadcasts_to …`, `primary_abstract_class`, bare method calls,
    /// …). Held as a raw expression for source-faithful re-emission.
    Unknown {
        expr: Expr,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    /// `alias new old` (keyword form), kept unresolved until after
    /// synthesis. The model walk only sees hand-written `def`s and
    /// enum-generated methods — columns, associations, `attr_accessor`
    /// and `attribute` are synthesized later, in
    /// `lower::model_to_library` — so resolving here would wrongly
    /// refuse an alias naming any of those. `lower_model_to_library_class`
    /// resolves it in body order (snapshot semantics: `old` is read as
    /// defined AT THIS POINT, not as finally defined) and copies the
    /// resolved `MethodDef` under `new`; an alias it can't resolve stays
    /// a refusal (gap in survey mode, error in strict mode), same as an
    /// ordinary unsupported construct.
    Alias {
        new: Symbol,
        old: Symbol,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
        #[serde(default, skip_serializing_if = "Span::is_synthetic")]
        span: Span,
    },
}

impl ModelBodyItem {
    /// Source span of this body item. The typed variants (Association /
    /// Validation / Callback) store the recognized call's span on the
    /// wrapper; the Expr-carrying variants read it off their payload.
    pub fn span(&self) -> Span {
        match self {
            Self::Association { span, .. }
            | Self::Validation { span, .. }
            | Self::Callback { span, .. }
            | Self::Alias { span, .. } => *span,
            Self::Scope { scope, .. } => scope.body.span,
            Self::Method { method, .. } => method.body.span,
            Self::Unknown { expr, .. } => expr.span,
        }
    }

    /// Return the leading comments attached to this item, regardless of
    /// variant — so emit code can fetch them without re-matching.
    pub fn leading_comments(&self) -> &[Comment] {
        match self {
            Self::Association { leading_comments, .. }
            | Self::Validation { leading_comments, .. }
            | Self::Scope { leading_comments, .. }
            | Self::Callback { leading_comments, .. }
            | Self::Method { leading_comments, .. }
            | Self::Unknown { leading_comments, .. }
            | Self::Alias { leading_comments, .. } => leading_comments,
        }
    }

    pub fn leading_comments_mut(&mut self) -> &mut Vec<Comment> {
        match self {
            Self::Association { leading_comments, .. }
            | Self::Validation { leading_comments, .. }
            | Self::Scope { leading_comments, .. }
            | Self::Callback { leading_comments, .. }
            | Self::Method { leading_comments, .. }
            | Self::Unknown { leading_comments, .. }
            | Self::Alias { leading_comments, .. } => leading_comments,
        }
    }

    pub fn leading_blank_line(&self) -> bool {
        match self {
            Self::Association { leading_blank_line, .. }
            | Self::Validation { leading_blank_line, .. }
            | Self::Scope { leading_blank_line, .. }
            | Self::Callback { leading_blank_line, .. }
            | Self::Method { leading_blank_line, .. }
            | Self::Unknown { leading_blank_line, .. }
            | Self::Alias { leading_blank_line, .. } => *leading_blank_line,
        }
    }

    pub fn set_leading_blank_line(&mut self, v: bool) {
        match self {
            Self::Association { leading_blank_line, .. }
            | Self::Validation { leading_blank_line, .. }
            | Self::Scope { leading_blank_line, .. }
            | Self::Callback { leading_blank_line, .. }
            | Self::Method { leading_blank_line, .. }
            | Self::Unknown { leading_blank_line, .. }
            | Self::Alias { leading_blank_line, .. } => *leading_blank_line = v,
        }
    }
}

/// What `belongs_to :x, counter_cache: …` updates on the parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CounterCache {
    /// `counter_cache: true` — updates `<table_name>_count` on the parent.
    Default,
    /// `counter_cache: :custom_count` — updates the named counter column.
    Column(Symbol),
}

/// One `before_add:`, `after_add:`, `before_remove:` or `after_remove:` option of a has_many.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssociationCallback {
    pub kind: Symbol,
    /// In their order; `None` when one of them is a form no target expands.
    pub handlers: Option<Vec<AssociationCallbackHandler>>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AssociationCallbackHandler {
    Method(Symbol),
    /// `->(owner, record) { … }`, its body as source: it closes over nothing, so a method of the owner's can hold it.
    Proc { owner: String, record: String, body: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Association {
    BelongsTo {
        name: Symbol,
        target: ClassId,
        foreign_key: Symbol,
        /// See `HasMany::foreign_key_explicit`.
        #[serde(default, skip_serializing_if = "is_false")]
        foreign_key_explicit: bool,
        optional: bool,
        /// Written with neither `optional:` nor `required:`, so `optional` is the app's
        /// `belongs_to_required_by_default` (`ingest::belongs_to_default`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        optional_unwritten: bool,
        /// `belongs_to :notifiable, polymorphic: true` — the target
        /// above is the assoc-name phantom; the real target set is
        /// resolved at ingest assembly from the inverse `as:` decls
        /// and recorded here (self-describing IR: every consumer sees
        /// the same set without re-scanning the app).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        polymorphic: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        polymorphic_targets: Vec<ClassId>,
        /// `belongs_to :creator, default: -> { Current.user }` — the
        /// lambda's BODY. Rails registers a `before_validation` at
        /// declaration time that writes this value whenever the reader
        /// is nil, which is how campfire's Room/Message/Boost get a
        /// creator without every call site naming one. Recorded here
        /// rather than expanded at ingest because the expansion needs
        /// the foreign-key ivar, which the model lowerer owns
        /// ([[feedback_self_describing_ir]]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<Expr>,
        /// `belongs_to :message, touch: true` — Rails stamps the
        /// PARENT's `updated_at` after this record is created, updated
        /// or destroyed, and again when this record is itself touched
        /// (which is what makes the cascade transitive: campfire's
        /// Boost touches its Message, whose touch touches its Room).
        ///
        /// Recorded rather than expanded at ingest for the same reason
        /// `default` is: the expansion needs the association reader and
        /// the nil guard, which the model lowerer owns
        /// ([[feedback_self_describing_ir]]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        touch: Option<Touch>,
        /// `belongs_to :board, counter_cache: true` / `:custom_count` — Rails
        /// increments the parent's counter column on create, decrements on
        /// destroy, and moves the count on foreign-key update.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        counter_cache: Option<CounterCache>,
        /// `belongs_to`/`delegated_type` `foreign_type:` — column that
        /// stores the associated class name. `None` means `<name>_type`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        foreign_type: Option<Symbol>,
        /// Associated record's key used for lookup and for delegated
        /// convenience names (`message_uuid` when `primary_key: :uuid`).
        /// `None` means `id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        primary_key: Option<Symbol>,
        /// `belongs_to :live_author, -> { where(active: true) }` — the
        /// scope lambda's body. Rails' reader and preload find the record
        /// through it, so a key whose record the scope excludes reads nil.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Expr>,
    },
    HasMany {
        name: Symbol,
        target: ClassId,
        foreign_key: Symbol,
        /// Written as `foreign_key:` rather than defaulted from the
        /// owner. A Concern splice rehomes only a defaulted key.
        #[serde(default, skip_serializing_if = "is_false")]
        foreign_key_explicit: bool,
        through: Option<Symbol>,
        /// The `source:` option as written. It names the association on
        /// the `through:` model that supplies the rows. Read it through
        /// [`Model::through_source`], which also covers an omitted
        /// `source:`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Symbol>,
        /// Written with `class_name:` or `source_type:`. Otherwise app
        /// assembly sets the `target` of a `through:` association to the
        /// class of its source association, as Rails does.
        #[serde(default, skip_serializing_if = "is_false")]
        class_explicit: bool,
        dependent: Dependent,
        /// `has_many :notifications, as: :notifiable` — this side is
        /// one implementor of the named polymorphic interface; rows
        /// are scoped by `<as>_type = OwnerClass` on `<as>_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_interface: Option<Symbol>,
        /// Association scope lambda body (`has_many :upvoted_stories,
        /// -> { where('votes.vote' => 1) ... }`) — a receiver-less
        /// `where`/`order` chain evaluated against the association's
        /// relation. Recorded so reader synthesis can graft it onto the
        /// seed; None for the unscoped common case.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Expr>,
        /// Association-extension block — `has_many :memberships do def
        /// grant_to(users) … end end`. Rails builds an anonymous module
        /// and mixes it into the CollectionProxy, so these methods live
        /// on the relation and read `proxy_association.owner` to get
        /// back to the record.
        ///
        /// Kept as the block's own `def`s rather than expanded here:
        /// the expansion needs the owner class, which the reader
        /// synthesis has and this parser does not. Empty for the
        /// blockless common case.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extension: Vec<MethodDef>,
        /// `before_add:` and its three siblings, as written, for the ruby family to expand (`ingest::has_many_hold`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        callbacks: Vec<AssociationCallback>,
        /// `primary_key: :source_id` — the OWNER column the foreign key
        /// matches (Rails' `join_primary_key`). `None` means the owner's
        /// own key, `id`. Every reader of this association must go
        /// through [`Association::owner_key`]; falling back to `id`
        /// silently returns the wrong rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        primary_key: Option<Symbol>,
        /// `inverse_of: :author` as written (not `false` or `nil`). Rails
        /// derives a defaulted foreign key from the inverse association
        /// (`derive_foreign_key`), which app assembly does once every
        /// model is ingested (`resolve_inverse_foreign_keys`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inverse_of: Option<Symbol>,
    },
    HasOne {
        name: Symbol,
        target: ClassId,
        foreign_key: Symbol,
        /// See `HasMany::foreign_key_explicit`.
        #[serde(default, skip_serializing_if = "is_false")]
        foreign_key_explicit: bool,
        dependent: Dependent,
        /// `has_one :x, through: :y`. The ruby family's reader and
        /// preload go through the hop (`apply_through_assoc_lowering`);
        /// anything else that would treat it as a direct query must
        /// refuse.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through: Option<Symbol>,
        /// See `HasMany::source`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Symbol>,
        /// See `HasMany::class_explicit`.
        #[serde(default, skip_serializing_if = "is_false")]
        class_explicit: bool,
        /// See `HasMany::as_interface`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_interface: Option<Symbol>,
        /// Association scope lambda body, same contract as
        /// [`HasMany::scope`] (`has_one :x, -> { where(name: "body") }`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Expr>,
        /// `autosave: true` — persist a built/assigned child after the
        /// owner saves. Default false, matching Rails. When true, the
        /// shared lowerer stashes via the writer and folds an
        /// `after_save` that stamps the FK (and `as:` type) then saves.
        #[serde(default, skip_serializing_if = "is_false")]
        autosave: bool,
        /// `validate: true` — the owner is invalid while its new or changed
        /// target is (Rails' `validate_single_association`). Default false,
        /// matching Rails for a has_one.
        #[serde(default, skip_serializing_if = "is_false")]
        validate: bool,
        /// `validate: false`, its own or a `with_options` block's: not the option left out, which `autosave: true` turns on.
        #[serde(default, skip_serializing_if = "is_false")]
        unvalidated: bool,
        /// `primary_key: :source_id` — the OWNER column the foreign key
        /// matches (Rails' `join_primary_key`). `None` means the owner's
        /// own key, `id`. Every reader of this association must go
        /// through [`Association::owner_key`]; falling back to `id`
        /// silently returns the wrong rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        primary_key: Option<Symbol>,
        /// See `HasMany::inverse_of`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inverse_of: Option<Symbol>,
    },
    HasAndBelongsToMany {
        name: Symbol,
        target: ClassId,
        join_table: Symbol,
        /// See `HasMany::scope`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Expr>,
        /// The join table's keys of the owner and of the target, where the declaration names them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        foreign_key: Option<Symbol>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        association_foreign_key: Option<Symbol>,
    },
}

impl Association {
    pub fn set_target(&mut self, to: ClassId) {
        match self {
            Association::BelongsTo { target, .. }
            | Association::HasMany { target, .. }
            | Association::HasOne { target, .. }
            | Association::HasAndBelongsToMany { target, .. } => *target = to,
        }
    }

    pub fn name(&self) -> &Symbol {
        match self {
            Association::BelongsTo { name, .. }
            | Association::HasMany { name, .. }
            | Association::HasOne { name, .. }
            | Association::HasAndBelongsToMany { name, .. } => name,
        }
    }

    /// The model its records are, which a polymorphic `belongs_to` does not name.
    pub fn target(&self) -> Option<&ClassId> {
        match self {
            Association::BelongsTo { polymorphic: true, .. } => None,
            Association::BelongsTo { target, .. }
            | Association::HasMany { target, .. }
            | Association::HasOne { target, .. }
            | Association::HasAndBelongsToMany { target, .. } => Some(target),
        }
    }

    /// The declared `primary_key:` option, if any. For `has_one` /
    /// `has_many` it names the OWNER column the foreign key matches;
    /// for `belongs_to` it names the TARGET column the foreign key
    /// matches. `None` means `id` (or the table's key) in both cases.
    pub fn declared_primary_key(&self) -> Option<&Symbol> {
        match self {
            Association::BelongsTo { primary_key, .. }
            | Association::HasMany { primary_key, .. }
            | Association::HasOne { primary_key, .. } => primary_key.as_ref(),
            Association::HasAndBelongsToMany { .. } => None,
        }
    }

    /// The owner-side column a `has_one` / `has_many` foreign key
    /// matches: the declared `primary_key:` or `id`.
    pub fn owner_key(&self) -> Symbol {
        self.declared_primary_key().cloned().unwrap_or_else(|| Symbol::from("id"))
    }
}

/// The `touch:` option on a `belongs_to`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Touch {
    /// `touch: true` — stamp the parent's `updated_at` only.
    UpdatedAt,
    /// `touch: :last_message_at` — Rails stamps that column ALONGSIDE
    /// `updated_at`, not instead of it. No corpus app writes this form
    /// yet; it is carried in the IR so the lowerer can refuse it by
    /// name rather than silently dropping the column.
    Column(Symbol),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dependent {
    #[default]
    None,
    Destroy,
    DestroyAsync,
    Delete,
    DeleteAll,
    Nullify,
    RestrictWithException,
    RestrictWithError,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Validation {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prepend: bool,
    pub attribute: Symbol,
    pub rules: Vec<ValidationRule>,
    /// `if: :pred` / `if: -> { … }` / `if: lambda { … }` / `if: proc { … }`.
    /// A Symbol and a zero-arity lambda/proc both become the guard
    /// expression `callback_condition` already builds for a callback:
    /// a Symbol is the predicate called on the record, and a lambda
    /// body is spliced where Rails `instance_exec`s it with `self` the
    /// record. `None` runs the rules on every save. When both this and
    /// `unless_cond` are set, the rules run only when `if:` holds and
    /// `unless:` does not. Anything else (an arity>0 lambda, a String,
    /// a captured local, a body survey mode had to stub with `nil`) is
    /// not stored; ingest refuses the whole call (the rule, for a
    /// condition in the rule's own hash) instead of checking
    /// unconditionally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_cond: Option<Expr>,
    /// `unless:` — see `if_cond`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_cond: Option<Expr>,
    /// A literal String `message:` from the rule's own hash, in place of
    /// the default message for every error the rules record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// A literal Symbol `message:` from the rule's own hash, naming the I18n
    /// error key used to look up the message while keeping the validator's
    /// own error type in `errors.details`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_key: Option<Symbol>,
    /// `message: I18n.t("errors.taken")`: the key, until `ingest::message_translations` has the locale files and
    /// writes the text into `message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_translation: Option<String>,
    /// What a `message:` Proc answers (`proc { I18n.t("taken") }`), its record parameter read as `self`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_proc: Option<Expr>,
    /// `strict:`: the class a failed rule raises with the full message, in place of recording the error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<Vec<Symbol>>,
}

/// Inclusive or exclusive numeric range from `inclusion: { in: 1..3 }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InclusionRange {
    pub begin: f64,
    pub end: f64,
    pub exclusive: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ValidationRule {
    Presence,
    Absence,
    /// `confirmation: true` / `{ case_sensitive: }`: the error is on `<attr>_confirmation`, and a nil confirmation
    /// passes. `case_sensitive` `None` is Rails' default, `true`.
    Confirmation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        case_sensitive: Option<bool>,
    },
    /// `acceptance: true` / `{ accept:, allow_nil: }`. `accept` holds the
    /// literal values Rails' `AcceptanceValidator` accepts (its default is
    /// `["1", true]`). `allow_nil` is from the validator's own hash or the
    /// call (the hash wins); `None` is Rails' default, which for this
    /// validator is `true`.
    Acceptance {
        accept: Vec<Literal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_nil: Option<bool>,
    },
    /// `uniqueness: true` / `{ scope:, case_sensitive:, allow_nil:,
    /// allow_blank:, conditions: }`. `scope` holds the names as written; an
    /// association name resolves to its foreign key when the check is
    /// built. `case_sensitive: false` compares `LOWER(col) = LOWER(value)`.
    /// `conditions:` runs against the uniqueness relation before `exists?`.
    Uniqueness {
        scope: Vec<Symbol>,
        case_sensitive: bool,
        #[serde(default)]
        allow_nil: bool,
        #[serde(default)]
        allow_blank: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conditions: Option<UniquenessConditions>,
    },
    Length {
        min: Option<u32>,
        max: Option<u32>,
        /// `is:` — the one length Rails accepts (`wrong_length`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is: Option<u32>,
        /// `message:` override for the length failure text. Forced by
        /// the Sequel front-end (`validates_min_length 10, :body,
        /// message: "..."`); Rails' `length: { minimum: 10, message:
        /// "..." }` lands here too when a fixture uses it. `None` →
        /// the Rails default text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// `allow_nil:` on the validator. `None` is Rails' default:
        /// a nil value fails `:minimum` and is skipped for a lone
        /// `:maximum`. `Some(true)` skips the check when the value
        /// is nil. `Some(false)` fails both bounds on nil.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_nil: Option<bool>,
    },
    Format {
        pattern: String,
        /// Ruby regex flags, restricted at ingest to the combinations
        /// every emit target can reproduce with Ruby's exact meaning:
        /// `i` (case-insensitive), `m` (Ruby's dot-matches-newline), or
        /// both — never `x` (extended) or an encoding/`o` flag, which
        /// stay a `format: with` survey gap instead. `#[serde(default)]`
        /// so JSON written before this field existed still loads.
        #[serde(default)]
        flags: String,
        /// `without:` — valid when the value does NOT match `pattern`.
        #[serde(default)]
        without: bool,
        /// `allow_nil:` / `allow_blank:`, from the validator's own hash
        /// or the call (the hash wins). `None` is unset: Rails then
        /// matches a nil or blank value's `to_s` like any other.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_nil: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_blank: Option<bool>,
    },
    Numericality {
        only_integer: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gt: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lt: Option<f64>,
        /// `greater_than_or_equal_to:` / `less_than_or_equal_to:`.
        /// The store guide uses the inclusive floor. Strict bounds stay
        /// `gt` / `lt`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gte: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lte: Option<f64>,
        /// `equal_to:` / `other_than:`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        eq: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        other_than: Option<f64>,
        /// `allow_nil:` / `allow_blank:`, from the validator's own hash
        /// or the call (the hash wins). `None` is unset: Rails then
        /// validates a nil or blank value like any other.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_nil: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_blank: Option<bool>,
        /// `in: a..b` / `a...b`: Rails' "must be in a..b" check.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        in_range: Option<InclusionRange>,
        /// The bounds no `f64` above holds, as `Comparison`'s checks: a Symbol's method, a lambda's body, a BigDecimal
        /// or a whole Float (`5.0`, which Rails' message prints with its `.0`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        read_bounds: Vec<(Symbol, Expr)>,
    },
    Inclusion {
        values: Vec<Literal>,
        /// `in: 1..3` / `1...3`. Numeric `Range#include?` is `cover?`,
        /// so the endpoints stay a range instead of an expanded list.
        /// `values` is empty when this is set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<InclusionRange>,
    },
    /// `exclusion: { in: […] }` / `validates_exclusion_of`: the value
    /// must NOT be one of `values`, or, with `range`, must not be covered
    /// by it. `nil` is reserved only when it's listed (no implicit
    /// `allow_nil`), never by a range. Rails' message is "is reserved".
    Exclusion {
        values: Vec<Literal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<InclusionRange>,
    },
    /// `inclusion: { in: ->(record) { … } }`, `in: -> { … }` or `in: :method`:
    /// the set Rails asks for at validation time, with the record as
    /// `self` (a lambda's parameter is `self`). `set.include?(value)`
    /// decides, so a nil set raises `NoMethodError` as it does in Rails.
    InclusionCall { set: Expr },
    /// `exclusion:` with a callable `in:`, as `InclusionCall`.
    ExclusionCall { set: Expr },
    /// `comparison:` (Rails' `ComparisonValidator`): each `(option, bound)` in written order, the option one of
    /// `greater_than`, `greater_than_or_equal_to`, `equal_to`, `less_than`, `less_than_or_equal_to` or `other_than`,
    /// the bound read on the record as it validates (a lambda's body with `self` the record, a Symbol's method, a
    /// literal). A nil or blank value is `:blank`.
    Comparison { checks: Vec<(Symbol, Expr)> },
    Custom {
        method: Symbol,
        /// `validate :m, if: :pred` / `unless: :pred` — the instance
        /// predicate guarding the check (Symbol conditions only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_method: Option<Symbol>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unless_method: Option<Symbol>,
    },
}

/// The callable passed to `uniqueness: { conditions: -> { … } }` (or
/// `->(record) { … }`). Evaluated on the uniqueness check's `Relation`
/// (with `param`, when given, bound to the record being validated).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UniquenessConditions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<Symbol>,
    pub body: Expr,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scope {
    pub name: Symbol,
    /// Lambda parameters, in source order (`scope :hottest, ->(user = nil,
    /// tags = nil) { … }`). Defaults are carried so the lowered class
    /// method reproduces them; a trailing relation parameter is appended
    /// at lowering time (see `push_scope_methods`).
    pub params: Vec<Param>,
    pub body: Expr,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Callback {
    pub hook: CallbackHook,
    /// Methods to invoke, in declaration order (`after_save :a, :b`).
    pub targets: Vec<Symbol>,
    /// `on: :create` / `:update` / `:destroy` lifecycle restriction.
    /// `None` fires on every occurrence of the hook. Ingest rejects
    /// (hook, on) combinations the lowering can't express — see
    /// `parse_callback`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<CallbackOn>,
    /// The further lifecycles of an `on: [:create, :update]` list, `on` holding its first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_on: Vec<CallbackOn>,
    pub condition: Option<Expr>,
    /// `prepend: true` — prepends each target to the front of a `before_*`
    /// callback chain (ahead of `dependent:` destroy hooks and earlier
    /// callbacks), matching Rails' `set_callback(..., prepend: true)`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub prepend: bool,
}

/// The `on:` restriction on a lifecycle callback declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackOn {
    Create,
    Update,
    Destroy,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackHook {
    BeforeValidation,
    AfterValidation,
    BeforeSave,
    AfterSave,
    BeforeCreate,
    AfterCreate,
    BeforeUpdate,
    AfterUpdate,
    BeforeDestroy,
    AfterDestroy,
    AfterCommit,
    /// `after_save_commit` — Rails' sugar for `after_commit … on:
    /// [:create, :update]`. It gets its own variant rather than an
    /// `on:` because `CallbackOn` names ONE lifecycle event and this
    /// one spans two; mapping it onto the bare `after_commit` hook
    /// instead would also fire it on DESTROY, which is the one event
    /// Rails excludes. The runtime already defines the hook by that
    /// name and fires it in the right two places.
    AfterSaveCommit,
    AfterRollback,
    /// `after_initialize :set_salt` — runs on construction and on load,
    /// the same `def after_initialize` the block form lowers to.
    AfterInitialize,
    /// `after_touch :note_presence` — runs after `touch` / `touch_later`.
    AfterTouch,
}

/// A formal parameter on a `MethodDef`. Carries the parameter name, an
/// optional default expression, and whether it binds by keyword
/// (`def f(amount, for_user: nil)`). Rest/block variants are still a
/// future gap (see `project_lowered_ir_gaps_for_runnability`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    /// Empty for nameless `**` or `...`; neither introduces a local binding.
    pub name: Symbol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Expr>,
    /// Keyword parameter — the Ruby emitter renders `name: default` /
    /// `name:` and call sites bind it by name via a kwargs hash.
    /// Emitters without a keyword concept render it as a trailing
    /// positional-with-default (an approximation; correct only until a
    /// transpiled call site on such a target passes keywords).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keyword: bool,
    /// Rest parameter (`*name`) — the Ruby-family emitters render
    /// `*name` and the body sees an Array. Emitters without a rest
    /// concept render it as a plain positional (an approximation;
    /// correct only while no transpiled call site passes extra args).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rest: bool,
    /// Anonymous full forwarding (`...`), not a named rest binding.
    /// Paired with ExprNode::ForwardArgs; preserves keyword and block
    /// identity without introducing locals that can capture user names.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forwarding: bool,
    /// Ingest flattened a source OPTIONAL KEYWORD (`style: :time`) into
    /// this positional-with-default. See `keeps_keywords` in
    /// `ingest::library_class` for when it does and does not.
    ///
    /// Nothing in emit reads this: the emitted parameter is an ordinary
    /// optional positional, which is the whole point of the
    /// approximation. It records the one fact the flattening destroys —
    /// that the ORIGINAL Ruby had no way to fill this slot positionally
    /// — which is what lets `lower::kwrest_forward` conclude that an
    /// argument sitting here can only be an erased `**`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_keyword: bool,
    /// Ingest flattened a source KEYWORD-REST (`**attributes`) into this
    /// trailing positional defaulting to `{}`. Same contract as
    /// [`Param::from_keyword`]: inert in emit, read only by
    /// `lower::kwrest_forward`, which needs to know which slot a
    /// forwarded keyword bundle is actually aimed at.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_kwrest: bool,
}

impl Param {
    /// This parameter's RBS kind.
    ///
    /// THE ONE PLACE THIS RULE LIVES. It was written out twice —
    /// `analyze::stamp_inferred_library_signatures` had it right and
    /// `lower::test_module_to_library::signature_from_params` had only
    /// the Optional/Required half, so a test helper's
    /// `def x(*messages, count: 1)` was declared
    /// `(untyped messages, untyped count)`. spinel then typed the
    /// parameter poly while its own codegen, reading the `def`, passed a
    /// `sp_PolyArray *` — eleven C errors across four campfire test
    /// binaries from one sentence being said twice.
    pub fn ty_kind(&self) -> crate::ty::ParamKind {
        use crate::ty::ParamKind;
        if self.forwarding {
            // Gradual inference fallback, not a named Array binding.
            // Only the native Ruby carrier is supported by emission.
            ParamKind::Rest
        } else if self.keyword && self.rest {
            ParamKind::KeywordRest
        } else if self.rest {
            ParamKind::Rest
        } else if self.keyword {
            ParamKind::Keyword { required: self.default.is_none() }
        } else if self.default.is_some() {
            ParamKind::Optional
        } else {
            ParamKind::Required
        }
    }

    pub fn positional(name: Symbol) -> Self {
        Self { name, default: None, keyword: false, rest: false, forwarding: false, from_keyword: false, from_kwrest: false }
    }

    pub fn with_default(name: Symbol, default: Expr) -> Self {
        Self { name, default: Some(default), keyword: false, rest: false, forwarding: false, from_keyword: false, from_kwrest: false }
    }

    pub fn keyword(name: Symbol, default: Option<Expr>) -> Self {
        Self { name, default, keyword: true, rest: false, forwarding: false, from_keyword: false, from_kwrest: false }
    }

    pub fn rest(name: Symbol) -> Self {
        Self { name, default: None, keyword: false, rest: true, forwarding: false, from_keyword: false, from_kwrest: false }
    }

    pub fn forwarding() -> Self {
        let mut param = Self::positional(Symbol::from(""));
        param.forwarding = true;
        param
    }

    pub fn as_str(&self) -> &str {
        self.name.as_str()
    }
}

impl std::fmt::Display for Param {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name.as_str())
    }
}

/// Statically resolved Ruby visibility. Strict targets do not yet enforce
/// Ruby's reflective dispatch contract (`send`, `public_send`, `respond_to?`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MethodVisibility {
    #[default]
    Public,
    Protected,
    Private,
}

/// Source formal shapes whose binding/arity contract is not retained yet.
/// This belongs to the declaration, independent of body rewrites or typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedFormal {
    Destructured,
    AnonymousRest,
    NoKeywords,
    /// Required positionals after a positional rest (`def f(*a, b)`) on
    /// a method a concern splices into a controller. The controller's
    /// action record has no slot after the rest, so the splice would
    /// move them in front of it.
    ControllerPosts,
}

impl UnsupportedFormal {
    pub fn description(self) -> &'static str {
        match self {
            Self::Destructured => "destructured positional parameters are not retained",
            Self::AnonymousRest => "anonymous positional rest is not retained",
            Self::NoKeywords => "the no-keywords constraint is not retained",
            Self::ControllerPosts => "required parameters after a positional rest on a method spliced into a controller are not retained",
        }
    }
}

impl MethodDef {
    /// What the name of a definition a later one of its name replaced starts with, then its number and `_`.
    const REPLACED: &str = "__roundhouse_replaced_";

    /// Names a definition a macro's later one of the name replaced, `number` among those of the call. Every pass
    /// sees it as a method of its own, and the emit writes the name it had, where the macro defined it.
    pub fn hide_replaced(&mut self, number: usize) {
        self.name = Symbol::from(format!("{}{number}_{}", Self::REPLACED, self.name.as_str()));
    }

    /// The name such a definition had; none for any other method.
    pub fn replaced_name(&self) -> Option<&str> {
        self.name.as_str().strip_prefix(Self::REPLACED)?.split_once('_').map(|(_, name)| name)
    }

    /// The name a call that runs while the class loads may reach it by: that of a replaced definition is the one it had.
    pub fn load_time_name(&self) -> &str {
        self.replaced_name().unwrap_or(self.name.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MethodDef {
    pub name: Symbol,
    pub receiver: MethodReceiver,
    /// Defaults to public when reading older serialized IR. Source ingest
    /// resolves lexical markers before model/concern bodies are flattened.
    #[serde(default)]
    pub visibility: MethodVisibility,
    pub params: Vec<Param>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_formals: Option<UnsupportedFormal>,
    /// Reject-only source fact for full-forwarding destination admission.
    /// Legacy anonymous `&` ingestion remains separate and unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_anonymous_block: bool,
    /// Block parameter declared at the `def` site (`def foo(x, &block)`).
    /// Distinct from `params` because it occupies the call-site `block:`
    /// slot, never `args:`. Present only when the method binds an
    /// incoming block to a name; methods that `yield` without naming the
    /// block, or that take no block at all, carry `None`. Default exists
    /// in IR today but is not yet consumed by analyzer/emit — landed
    /// ahead of `ExprNode::ProcRef` work (issue #25) so construction
    /// sites can be swept in one commit, decoupled from the
    /// Proc-as-value semantics that will read this field later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_param: Option<Param>,
    /// Span of the method's name token in the `def` header (`show` in
    /// `def show`). The body's spans start at its first statement, so
    /// without this the header itself has no position: nothing to hover,
    /// nothing for go-to-definition to land on, no place to start
    /// find-references from. Synthetic for methods the lowerings
    /// synthesize.
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub name_span: Span,
    pub body: Expr,
    pub signature: Option<Ty>,
    pub effects: EffectSet,
    /// Class/module the method is defined under, if any. `None` for
    /// top-level `def`s. Used by the body-typer to seed `self_ty` when
    /// analyzing library-shape code (runtime_src) — Rails app ingest
    /// holds this info on the enclosing Model/Controller struct
    /// instead. Carried as the last-segment name (e.g. `Base`, not
    /// `ActiveRecord::Base`), matching how `Const { path }` types.
    #[serde(default)]
    pub enclosing_class: Option<Symbol>,
    /// Calling-convention intent — Ruby blurs attribute access and
    /// zero-arg method calls (`obj.foo` could be either), but TS,
    /// Rust, Go, and Crystal need the distinction at emit time.
    /// Lowerers and ingest record what they know by construction;
    /// emitters consume to decide getter/field syntax vs method-call
    /// parens. Defaults to `Method` for backward compatibility with
    /// older serializations and for source-defined methods that
    /// don't tag themselves.
    #[serde(default)]
    pub kind: AccessorKind,
    /// True when this method must be awaited (TS `async`, Rust
    /// `async fn`, Python `async def`). Set by Phase 1's seed
    /// pass for methods named in the active deployment profile's
    /// adapter manifest, and grown by Phase 2's fixed-point
    /// propagation through the call graph. Always `false` under
    /// the default `node-sync` profile — the seed list is empty,
    /// nothing propagates, emit is unchanged.
    #[serde(default)]
    pub is_async: bool,
    /// True when the method body mutates instance state — either
    /// directly (`@ivar = …`, `self[k] = v`, `self.attr = v`) or
    /// transitively (calls another method on `self` that does).
    /// Filled by `analyze::mutates_self` as an IR-side annotation;
    /// strict-typed targets (Rust `&mut self`, Crystal `def` vs
    /// mutating-flag conventions, future Kotlin/Swift) read the
    /// flag to pick the receiver shape at emit time. Permissive
    /// targets (TS, Ruby) ignore it. Defaults to `false`; the
    /// analyze pass overrides per class via the transitive walk.
    #[serde(default)]
    pub mutates_self: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessorKind {
    /// Real method — call with parens (`obj.foo()` in TS, `obj.foo()`
    /// in Rust, etc.). The default. Source-defined `def foo` lands here
    /// unless it's recognized as an attr_reader/writer pattern.
    #[default]
    Method,
    /// Reads as a field/property/getter. Zero-arg, no side effects,
    /// body conceptually pure data access (an `@ivar`, a frozen
    /// constant, a derived value). TS: `get foo()` or bare `foo: T`
    /// field; Rust: a field read; Crystal: getter macro form.
    /// Synthesized by `attr_reader`/`attr_accessor` lowering and by
    /// has_many/belongs_to association readers.
    AttributeReader,
    /// Writes a field. Single param, body assigns to a field.
    /// TS: `set foo(v)` or field assign; Rust: field write; Crystal:
    /// setter macro. Synthesized by `attr_writer`/`attr_accessor`
    /// lowering.
    AttributeWriter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MethodReceiver {
    Instance,
    Class,
}

// Library classes -------------------------------------------------------

/// A non-model class living under `app/models/`. Surfaced by lowerings
/// like has_many specialization (`ArticleCommentsProxy`) — the file is
/// in the models directory but the class doesn't extend
/// `ApplicationRecord` / `ActiveRecord::Base`, so the model emission
/// path's table-name/columns/modelRegistry scaffolding doesn't apply.
/// Emitted as a plain class in each target language.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LibraryClass {
    pub name: ClassId,
    /// True when the source declared this with `module` rather than
    /// `class`. Carried because Ruby (and Spinel) require the
    /// distinction at use sites: `include X` works only on a Module
    /// and raises TypeError on a Class. Without this flag, mixin
    /// modules emitted as classes would fail to compile when their
    /// including class hits the `include` call.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_module: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ClassId>,
    /// Span of the superclass constant path when ingested from source.
    /// Synthetic for synthesized classes and modules with no parent.
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub parent_span: Span,
    /// What this opening ran, in run order: see [`crate::class_body`].
    /// It holds the class's constants (`LibraryClass::constants`), the class
    /// object's own `@x` and `@@x` writes (`ran.variables()`): methods
    /// inherit, but an `@x` does not. It holds the calls no other list takes
    /// too (`LibraryClass::calls`), and the includes (`LibraryClass::includes`).
    #[serde(default, skip_serializing_if = "crate::class_body::ClassBody::is_empty")]
    pub ran: crate::class_body::ClassBody,
    /// Schema columns this class stores that the DB declares NULLABLE.
    /// The slot types already say `Union{[T, Nil]}`, but that shape is
    /// not by itself a column: a framework slot like Flash's `@notice`
    /// carries the same type, and a target may legitimately represent
    /// the two differently. Go does — its `String?` collapses to plain
    /// `string` with "" standing in for nil, which is right for an
    /// absent flash notice and wrong for a nullable column, where NULL
    /// and "" are different values in the database. The lowerer knows
    /// which is which, so it records it here rather than leaving each
    /// emitter to re-derive it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nullable_columns: Vec<Symbol>,
    /// Segments of this class's own name that the source never opened as a lexical scope. A compact
    /// `module Jquery::Rails` goes through `Jquery` and `Rails`, yet its body is inside only `Jquery::Rails`, so
    /// a bare `Rails` there is the top-level one. Emitters that nest every segment need this to keep that reading.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unopened_name_segments: Vec<Symbol>,
    /// Provenance tag for synthesized classes. `None` for source-derived
    /// classes; populated when the lowerer creates per-resource
    /// specializations (e.g. `<Model>Row`, `<Resource>Params`) so future
    /// per-target collapsers can group structurally-identical instances
    /// without rerunning equivalence detection. The tag carries the
    /// originating template plus the (resource, fields) tuple that
    /// instantiated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<LibraryClassOrigin>,
    /// Class-body `if` / `unless` statements whose branches define
    /// methods. See [`ConditionalDefinitions`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_definitions: Vec<ConditionalDefinitions>,
    /// True when the class body itself says `extend T::Generic`, i.e. the
    /// class is a Sorbet generic and `Foo[Bar]` on it applies type
    /// arguments rather than indexing. `T::Sig` / `T::Helpers` don't set it,
    /// and a module never does, so `Mod[X]` on one stays a `[]` send.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_sorbet_generic: bool,
    /// True when the class or module included an `ActionView::Helpers::*`
    /// marker module that ingest drops from `includes`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub includes_view_helpers: bool,
}

impl LibraryClass {
    /// An empty class called `name`. A literal names the fields it sets and
    /// ends with `..LibraryClass::new(name)`, so that adding or removing a
    /// field does not edit the places that leave it empty.
    pub fn new(name: ClassId) -> Self {
        Self {
            ran: Default::default(),
            name,
            is_module: false,
            parent: None,
            parent_span: Span::synthetic(),
            nullable_columns: Vec::new(),
            unopened_name_segments: Vec::new(),
            origin: None,
            conditional_definitions: Vec::new(),
            is_sorbet_generic: false,
            includes_view_helpers: false,
        }
    }

    /// The class body's calls that no other list takes, in run order.
    pub fn calls(&self) -> impl DoubleEndedIterator<Item = &Expr> + Clone {
        self.ran.calls()
    }

    pub fn calls_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Expr> {
        self.ran.calls_mut()
    }

    pub fn has_calls(&self) -> bool {
        self.calls().next().is_some()
    }

    /// Drops the calls `keep` refuses.
    pub fn retain_calls(&mut self, keep: impl FnMut(&Expr) -> bool) {
        self.ran.retain_calls(keep);
    }

    /// The same, for what also changes a call it keeps.
    pub fn retain_calls_mut(&mut self, keep: impl FnMut(&mut Expr) -> bool) {
        self.ran.retain_calls_mut(keep);
    }

    /// Drops the calls at `indices` of [`LibraryClass::calls`].
    pub fn remove_calls(&mut self, indices: &[usize]) {
        self.ran.remove_calls(indices);
    }

    /// A call a pass makes, placed by where it is written.
    pub fn add_call(&mut self, call: Expr) {
        self.ran.add_call(call);
    }

    /// `calls`, ahead of the call at `index` of [`LibraryClass::calls`].
    pub fn insert_calls(&mut self, index: usize, calls: impl IntoIterator<Item = Expr>) {
        self.ran.insert_calls(index, calls);
    }

    /// Gives the class another body and keeps its methods, which assigning `ran` would drop. For a class just
    /// made: what its macros defined would lose its place.
    pub fn replace_body(&mut self, ran: crate::class_body::ClassBody) {
        debug_assert!(!self.methods().any(|m| m.replaced_name().is_some()));
        let methods = self.take_methods();
        self.ran = ran;
        self.add_methods(methods);
    }

    /// The class's methods, in run order.
    pub fn methods(&self) -> impl DoubleEndedIterator<Item = &MethodDef> + Clone + '_ {
        self.ran.methods()
    }

    pub fn methods_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut MethodDef> + '_ {
        self.ran.methods_mut()
    }

    /// The body of each method, then the value of each constant.
    pub fn bodies_mut(&mut self) -> impl Iterator<Item = &mut Expr> + '_ {
        self.ran.bodies_mut()
    }

    pub fn has_methods(&self) -> bool {
        self.methods().next().is_some()
    }

    pub fn method_count(&self) -> usize {
        self.methods().count()
    }

    /// The method at `index` of [`LibraryClass::methods`].
    pub fn method_at(&self, index: usize) -> &MethodDef {
        self.methods().nth(index).expect("a method at the index")
    }

    pub fn method_at_mut(&mut self, index: usize) -> &mut MethodDef {
        self.methods_mut().nth(index).expect("a method at the index")
    }

    pub fn add_method(&mut self, method: MethodDef) {
        self.ran.add_method(method);
    }

    pub fn add_methods(&mut self, methods: impl IntoIterator<Item = MethodDef>) {
        self.ran.add_methods(methods);
    }

    /// See [`ClassBody::add_overridable_methods`].
    pub fn add_overridable_methods(&mut self, methods: impl IntoIterator<Item = MethodDef>) {
        self.ran.add_overridable_methods(methods);
    }

    /// Drops the methods `keep` refuses.
    pub fn retain_methods(&mut self, mut keep: impl FnMut(&MethodDef) -> bool) {
        self.ran.extract_methods(|method| !keep(method));
    }

    /// Removes the methods `taken` picks, and gives them.
    pub fn extract_methods(&mut self, taken: impl FnMut(&mut MethodDef) -> bool) -> Vec<MethodDef> {
        self.ran.extract_methods(taken)
    }

    /// Removes every method, and gives them.
    pub fn take_methods(&mut self) -> Vec<MethodDef> {
        self.ran.extract_methods(|_| true)
    }

    /// The methods of a class given up for them.
    pub fn into_methods(mut self) -> Vec<MethodDef> {
        self.take_methods()
    }

    pub fn set_methods(&mut self, methods: Vec<MethodDef>) {
        self.take_methods();
        self.add_methods(methods);
    }

    /// For what changes the methods as a list.
    pub fn edit_methods<R>(&mut self, edit: impl FnOnce(&mut Vec<MethodDef>) -> R) -> R {
        self.ran.edit_methods(edit)
    }

    /// The class with `methods` added: what a literal ends with.
    pub fn with_methods(mut self, methods: impl IntoIterator<Item = MethodDef>) -> Self {
        self.add_methods(methods);
        self
    }

    /// The class's constants, each a name and its value, in run order.
    pub fn constants(&self) -> impl DoubleEndedIterator<Item = &(Symbol, Expr)> + Clone + '_ {
        self.ran.constants()
    }

    /// The constants that are the class's own (`Outer::LIMIT`), without the top-level ones it only hosts.
    pub fn own_constants(&self) -> impl DoubleEndedIterator<Item = &(Symbol, Expr)> + Clone + '_ {
        self.ran.own_constants()
    }

    /// The top-level constants (`::LIMIT`) the class only hosts.
    pub fn hosted_constants(&self) -> impl DoubleEndedIterator<Item = &(Symbol, Expr)> + Clone + '_ {
        self.ran.hosted_constants()
    }

    /// Whether `constant`, one of [`LibraryClass::constants`], is a top-level one.
    pub fn hosts(&self, constant: &(Symbol, Expr)) -> bool {
        self.hosted_constants().any(|hosted| std::ptr::eq(hosted, constant))
    }

    /// Each constant's value by the full name Ruby gives it: `Outer::LIMIT` for the class's own, `LIMIT` for a
    /// top-level one it hosts.
    pub fn constants_by_full_name(&self) -> impl Iterator<Item = (String, &Expr)> + '_ {
        self.constants().map(|constant| {
            let (name, value) = constant;
            let full = if self.hosts(constant) { name.as_str().to_string() } else { format!("{}::{name}", self.name.0) };
            (full, value)
        })
    }

    pub fn constants_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut (Symbol, Expr)> + '_ {
        self.ran.constants_mut()
    }

    pub fn constant_at(&self, index: usize) -> &(Symbol, Expr) {
        self.constants().nth(index).expect("a constant at this index")
    }

    pub fn constant_count(&self) -> usize {
        self.constants().count()
    }

    pub fn has_constants(&self) -> bool {
        self.constants().next().is_some()
    }

    /// The same as a list of its own.
    pub fn cloned_constants(&self) -> Vec<(Symbol, Expr)> {
        self.constants().cloned().collect()
    }

    /// One more constant, placed by where it is written.
    pub fn add_constant(&mut self, name: Symbol, value: Expr) {
        self.ran.add_constant(name, value);
    }

    /// Drops the constants, and answers them.
    pub fn take_constants(&mut self) -> Vec<(Symbol, Expr)> {
        let constants = self.cloned_constants();
        self.ran.retain_constants(|_| false);
        constants
    }

    /// Keeps the constants `keep` answers for.
    pub fn retain_constants(&mut self, keep: impl FnMut(&(Symbol, Expr)) -> bool) {
        self.ran.retain_constants(keep);
    }

    /// The modules this opening includes.
    pub fn includes(&self) -> impl DoubleEndedIterator<Item = &ClassId> + Clone + '_ {
        self.include_entries().map(|include| &include.module)
    }

    /// Each include with its span and statement.
    pub fn include_entries(&self) -> impl DoubleEndedIterator<Item = &Include> + Clone + '_ {
        self.ran.includes()
    }

    fn include_entry(&self, index: usize) -> &Include {
        self.include_entries().nth(index).expect("an include at this index")
    }

    /// [`Include::source`] of the include at `index`.
    pub fn include_source(&self, index: usize) -> Option<Span> {
        self.include_entry(index).source()
    }

    /// The same as a list of its own.
    pub fn cloned_includes(&self) -> Vec<ClassId> {
        self.includes().cloned().collect()
    }

    pub fn include_at(&self, index: usize) -> &ClassId {
        &self.include_entry(index).module
    }

    pub fn include_span_at(&self, index: usize) -> Span {
        self.include_entry(index).span
    }

    pub fn include_count(&self) -> usize {
        self.include_entries().count()
    }

    pub fn has_includes(&self) -> bool {
        self.include_entries().next().is_some()
    }

    pub fn has_include(&self, module: &ClassId) -> bool {
        self.includes().any(|m| m == module)
    }

    /// Where each `include` call is, in step with [`LibraryClass::includes`];
    /// synthetic for one no source wrote.
    pub fn include_spans(&self) -> impl DoubleEndedIterator<Item = &Span> + Clone + '_ {
        self.include_entries().map(|include| &include.span)
    }

    /// Keeps the modules `keep` answers for.
    pub fn retain_includes(&mut self, mut keep: impl FnMut(&ClassId) -> bool) {
        self.ran.retain_includes(|include| keep(&include.module));
    }

    /// Keeps the entries `keep` answers for, where it needs an include's span.
    pub fn retain_include_entries(&mut self, keep: impl FnMut(&Include) -> bool) {
        self.ran.retain_includes(keep);
    }

    /// The included modules, to rename in place.
    pub fn includes_mut(&mut self) -> impl Iterator<Item = &mut ClassId> + '_ {
        self.ran.includes_mut().map(|include| &mut include.module)
    }

    pub fn include_mut(&mut self, index: usize) -> &mut ClassId {
        self.includes_mut().nth(index).expect("an include at this index")
    }

    pub fn clear_includes(&mut self) {
        self.ran.retain_includes(|_| false);
    }

    /// `module` at `index`.
    pub fn insert_include(&mut self, index: usize, module: ClassId, span: Span) {
        self.ran.insert_include(index, Include { module, span });
    }

    /// The includes of another opening of this class that this one lacks.
    pub fn include_missing(&mut self, other: &LibraryClass) {
        let missing: Vec<Include> =
            other.include_entries().filter(|include| !self.has_include(&include.module)).cloned().collect();
        missing.into_iter().for_each(|include| self.ran.add_include(include));
    }

    /// One more `include`, after those there are.
    pub fn push_include(&mut self, module: ClassId, span: Span) {
        self.ran.add_include(Include { module, span });
    }

    /// An `include` a pass adds ahead of the others, with no source.
    pub fn prepend_include(&mut self, module: ClassId) {
        self.insert_include(0, module, Span::synthetic());
    }

    /// The first of this opening's spans that points at a source, which
    /// says the file it was read from. A method's name comes before its
    /// body: an `attr_reader`'s reader has a synthesized body but the name
    /// it was written with. A body that only sets a class-level variable
    /// (`@configured = true`) has that write's span. An opening holding
    /// nothing but nested classes has none.
    pub fn source_span(&self) -> Option<Span> {
        std::iter::once(self.parent_span)
            .chain(self.include_spans().copied())
            .chain(self.constants().map(|(_, v)| v.span))
            .chain(self.methods().map(|m| m.name_span))
            .chain(self.methods().map(|m| m.body.span))
            .chain(self.ran.variables().map(|e| e.span))
            .chain(self.ran.calls().map(|c| c.span))
            .find(|s| !s.is_synthetic())
    }

    /// A file of constants alone, which declares no class
    /// (`LibraryClassOrigin::FileConstants`).
    pub fn is_file_constants(&self) -> bool {
        matches!(self.origin, Some(LibraryClassOrigin::FileConstants))
    }

    /// The members and the `Data.define` span of a class that a
    /// file-level `X = Data.define(…)` creates.
    pub fn data_define(&self) -> Option<(&[Symbol], Span)> {
        match &self.origin {
            Some(LibraryClassOrigin::DataDefine { members, span, .. }) => Some((members, *span)),
            _ => None,
        }
    }

    /// The subclass a generated base serves: `X` for the base of a
    /// `class X < Struct.new(…)` or `class X < Data.define(…)`.
    pub(crate) fn generated_base_owner(&self) -> Option<&Symbol> {
        match &self.origin {
            Some(LibraryClassOrigin::StructSuperclass { owner, .. }) => Some(owner),
            Some(LibraryClassOrigin::DataDefine { superclass_of, .. }) => superclass_of.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn data_constructor_visibility(&self) -> Option<Span> {
        self.data_define()?;
        self.ran.calls().find(|call| {
            let ExprNode::Send { method, args, .. } = &*call.node else { return false };
            let class_side = method.as_str() == "private_class_method"
                || (call.decisions & crate::expr::SINGLETON_BODY != 0 && method.as_str() == "private");
            class_side && args.iter().any(|arg| matches!(&*arg.node, ExprNode::Lit { value: Literal::Sym { value } }
                if matches!(value.as_str(), "new" | "[]" | "allocate")))
        }).map(|call| call.span)
    }

    /// Source statements that touch an `@ivar` (`touches_class_ivar`), which
    /// need source-ordered emission. Synthetic `mattr_*` / `cattr_*` `@@`
    /// seeds and other framework initialization stay on the partitioned
    /// path.
    pub fn has_source_ivar_initializers(&self) -> bool {
        self.ran.variables().any(|expr| {
            !expr.span.is_synthetic() && crate::lower::model_to_library::touches_class_ivar(expr)
        })
    }
}

/// One property of a [`LibraryClassOrigin::RepresentableDecorator`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepresentableField {
    /// The property name; its value is read by `representable_<name>`.
    pub name: Symbol,
    /// The JSON key (`as:`, else the name).
    pub key: String,
    /// The representer `extend:` names, when the value is rendered by
    /// another one.
    pub nested: Option<ClassId>,
}

/// What synthesized a `LibraryClass`. Used by per-target collapsers to
/// fold structurally-equivalent instances back to a generic shape (e.g.
/// `Record<string, FieldType>`-style narrowing in TS) when the target
/// can express it. Per `project_specialization_strategy.md`, collapse
/// is per-emitter, not per-lowerer; the IR carries enough info for any
/// emitter to make the call without re-detecting equivalence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "template", rename_all = "snake_case")]
pub enum LibraryClassOrigin {
    /// The `has_one` builders of a model (ruby family), in the module the model includes first, as Rails'
    /// GeneratedAssociationMethods: the model's own methods and its concerns override them and reach them by `super`.
    GeneratedAssociationMethods,
    /// Methods lifted from a constant-assigned `Data.define` block. The call span
    /// links this class to its owner's constant so emission restores the block
    /// without changing its declaration order or lexical scope.
    DataFactory {
        declaration_span: Span,
    },
    /// Validated Alba source declarations expanded to ordinary methods before
    /// inference. Analysis checks each constructor site, not a joined type
    /// alone. This remains a source library class, not a model/params sibling.
    AlbaResource {
        declaration_span: Span,
    },
    /// A `Representable::Decorator` expanded to ordinary methods before
    /// inference (`ingest::representable`): `representable_<name>`
    /// readers, `to_hash`, `as_json_str`. `fields` lets
    /// `lower::as_json_poro` settle each value's JSON encoder from its
    /// analyzed type.
    RepresentableDecorator {
        declaration_span: Span,
        fields: Vec<RepresentableField>,
    },
    /// An `ActiveModel::Serializer` expanded by
    /// `ingest::active_model_serializer`: its attributes, in declaration
    /// order (each read by `ams_<name>`).
    ActiveModelSerializer {
        declaration_span: Span,
        fields: Vec<Symbol>,
    },
    /// Per-resource params holder synthesized from a controller's
    /// `permit([:f1, :f2, …])` declaration. `resource` is the singular
    /// model name (e.g. `:article`); `fields` is the permitted column
    /// list in declaration order.
    ResourceParams {
        resource: Symbol,
        fields: Vec<Symbol>,
    },
    /// Per-model row holder synthesized from a model's schema columns.
    /// `resource` is the singular model name; `fields` is every column
    /// in schema order (id, …, created_at, updated_at).
    ResourceRow {
        resource: Symbol,
        fields: Vec<Symbol>,
    },
    /// The class a `class X < Struct.new(:a, :b)` superclass EXPRESSION
    /// was turned into. `owner` is the subclass's full path; `members`
    /// are the struct's fields in declaration order. Carried so a
    /// reader of the emitted tree — or a later pass — can tell this
    /// class from one the app wrote, and so a target that has a native
    /// struct can recognize the shape instead of re-detecting it.
    StructSuperclass {
        owner: Symbol,
        members: Vec<Symbol>,
        #[serde(default)]
        keyword_init: bool,
    },
    /// The class a `X = Struct.new(:a, :b)` constant in a class or
    /// module body defines, named `<owner>::X`.
    StructConstant {
        members: Vec<Symbol>,
        keyword_init: bool,
        /// `keyword_init: false` written out: Ruby then passes a keyword
        /// call as one Hash to the first member, as the positional
        /// constructor does. Omitted, Ruby binds keywords by member name.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        positional_written: bool,
        /// The model keeps the constant too ([`crate::app::App::struct_constants_kept`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        kept: bool,
    },
    /// A `Dry::Struct` class lowered into its readers and constructor
    /// (`ingest::dry_struct`). Carried so a target can tell the coercions
    /// it generated from the app's own code.
    DryStruct,
    /// A `Dry::Initializer` class given its constructor and readers
    /// (`ingest::dry_initializer`), for the same reason.
    DryInitializer,
    /// A `Dry::Validation::Contract` given its `call`, a `Dry::Schema`
    /// constant's class, or what they share (`ingest::dry_validation`).
    DryValidation,
    /// dry-monads' Result and do-notation stand-ins (`ingest::dry_monads`).
    DryMonads,
    /// The class a file-level `X = Data.define(:a, :b)` creates.
    /// `members` are the literal
    /// Symbol members in declaration order; `span` is the
    /// `Data.define` call. The statements of a `do … end` block are the
    /// class body, and its constants are the class's `constants`. Ruby
    /// runs the block with `self` as the class, but with the top level
    /// as its lexical scope. Ruby and Spinel emit the factory again;
    /// other targets have no Data representation and reject it.
    DataDefine {
        members: Vec<Symbol>,
        span: Span,
        /// The full path of `X` when this is the generated base of a
        /// `class X < Data.define(:a, :b)`, as `StructSuperclass`'s `owner`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        superclass_of: Option<Symbol>,
    },
    /// The `Oj` stand-in an app under `Oj.mimic_JSON` reaches (`ingest::oj`).
    Oj,
    /// The `MultiJson` stand-in an app on multi_json's oj adapter reaches (`ingest::multi_json`).
    MultiJson,
    /// A serializer of an app on active_model_serializers 0.8, its body expanded (`ingest::active_model_serializer_08`).
    ActiveModelSerializer08,
    /// Not a class: an autoloaded app file that declares no class or
    /// module and holds only file-level constants (`RemoteThing =
    /// Thing`, `Labels = LabelFactory.build(...)`). Named for the
    /// constant Rails' autoloader maps the file to (else its first), so
    /// the file keeps that path; `constants` are the file's writes, in
    /// source order, and a read of any of them requires the file. The
    /// analyzer gives it no class entry (an alias of a class resolves to
    /// that class through the source index) and types each
    /// value as a top-level constant; the CRuby, JRuby and Spinel trees
    /// write the constants at the top level of the file, and every other target
    /// refuses it (`project::refuse_file_constants`).
    FileConstants,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileAliasUse {
    pub file: std::path::PathBuf,
    pub start: u32,
    pub end: u32,
    pub how: crate::ident::Symbol,
    pub owner: String,
    pub constant: String,
}

/// A graphql-ruby object type (a class descending from
/// `GraphQL::Schema::Object`), as `ingest::graphql_ruby` read it.
/// Analysis-only: the methods it synthesized onto the library class
/// (`synthesized`) let inference type each field the way graphql-ruby
/// resolves it, and leave at the start of lowering, so no emitter
/// sees them. The class's `field` calls stay in `LibraryClass::calls`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphqlObjectType {
    pub class: ClassId,
    /// Fields in declaration order, inherited ones first.
    pub fields: Vec<GraphqlField>,
    /// Methods this pass added to the library class, by name.
    pub synthesized: Vec<Symbol>,
    /// A `resolver:`/`mutation:` class a field resolves through, not
    /// an object type: no fields of its own, and only its synthesized
    /// methods are checked (search_object calls the rest).
    #[serde(default, skip_serializing_if = "is_false")]
    pub resolver: bool,
    /// Class-level calls along its chain the ingest pass did not read, so
    /// the coverage line can name them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread_macros: Vec<Symbol>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphqlField {
    /// The Ruby (underscored) field name, as declared.
    pub name: Symbol,
    /// The `field` call.
    pub span: Span,
    /// `null: true`, or no `null:` (graphql-ruby's default is nullable).
    pub nullable: bool,
    /// The declared return type, when it names an object type this
    /// pass also read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_type: Option<ClassId>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub list: bool,
    /// The synthesized method holding the value graphql-ruby would
    /// resolve, or why there is none.
    pub resolution: GraphqlResolution,
    /// Extensions its field class applies to every field that could not be
    /// shown to keep the value, so the coverage line can name them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unproven_extensions: Vec<Symbol>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GraphqlResolution {
    Value { method: Symbol },
    /// Resolves through the type's own `method`, whose parameters do
    /// not take the declared arguments (one no argument fills, or an
    /// argument with no parameter). graphql-ruby's call would fail;
    /// the method is neither called nor checked.
    Arguments { method: Symbol },
    Skipped { reason: String },
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A top-level callable: no instance state, no inheritance, fully
/// resolvable at the call site as `<module_path>.<name>(args)`.
/// Per-target emitters pick the idiomatic surface form:
///
/// - Spinel / Crystal / Ruby: class method on a module
///   (`module Views::Articles; def self.article(a); …; end; end`)
/// - TypeScript / Python: exported function in a module file
///   (`export function article(a: Article): string { … }`)
/// - Rust / Go: package-level function (`pub fn article(a: &Article) -> String`)
/// - Elixir: `def` inside a `defmodule` (the file = module)
///
/// The IR commits to the semantics; the surface form is the
/// emitter's call. Per-template view bodies are the canonical
/// producer; `RouteHelpers` / `Importmap` / `Schema` / `Seeds` are
/// future migrations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LibraryFunction {
    /// Module path the function lives under, e.g.
    /// `["Views", "Articles"]`. Empty for top-level (rare; views
    /// always have at least one segment).
    pub module_path: Vec<crate::ident::Symbol>,
    /// The function's own name, e.g. `"article"`. Together with
    /// `module_path` forms the dispatch key
    /// (`Views::Articles.article`).
    pub name: crate::ident::Symbol,
    pub params: Vec<Param>,
    /// Preserve declaration facts when adapting a source MethodDef.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_formals: Option<UnsupportedFormal>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_anonymous_block: bool,
    pub body: Expr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<crate::ty::Ty>,
    #[serde(default, skip_serializing_if = "is_pure_effects")]
    pub effects: crate::effect::EffectSet,
    /// Set by Phase 2's async-color propagation when this function's
    /// body calls (transitively) a method in the active deployment
    /// profile's adapter manifest. Drives `export async function`
    /// emission and `Promise<T>` return-type wrapping. Defaults to
    /// false, so non-async profiles emit byte-equivalent to pre-
    /// Phase-3.
    #[serde(default)]
    pub is_async: bool,
}

fn is_pure_effects(e: &crate::effect::EffectSet) -> bool {
    e.is_pure()
}

// Controllers -----------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Controller {
    pub name: ClassId,
    pub parent: Option<ClassId>,
    /// Span of the superclass constant path when ingested from source.
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub parent_span: Span,
    /// Source-ordered class body. Same shape as `Model.body` — the
    /// emitter iterates in order so `private` markers land at the right
    /// position and unknown class-body calls round-trip verbatim.
    pub body: Vec<ControllerBodyItem>,
    /// The class body's last `layout` call, if any. What an action
    /// renders in is `crate::controller_layout`'s to say; analyze seeds
    /// each layout view's ivar types from the actions that render in it.
    #[serde(default, skip_serializing_if = "LayoutDecl::is_inherit")]
    pub layout: LayoutDecl,
    /// Empty-bodied top-level classes declared alongside the controller
    /// in its source file — lobsters' `login_controller.rb` opens with
    /// `class LoginFailedError < StandardError; end` and four siblings
    /// that the actions raise/rescue. Only the empty-body shape is
    /// captured; a sibling with real methods stays dropped. The Ruby
    /// emit path re-declares these ahead of the controller class.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sibling_classes: Vec<SiblingClass>,
    /// Rails' Content-Security-Policy middleware answers this controller's responses: the app has a policy, or the
    /// controller sets one (`ingest::controller_csp`). `process_action` then writes the header after the chain.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub csp_header: bool,
    /// Enclosing lexical module/class nesting from source (`Module.nesting`,
    /// innermost enclosing namespace first, excluding the controller itself).
    /// Preserved separately from `name` because `class Admin::WidgetsController`
    /// and `module Admin; class WidgetsController` have different constant
    /// lookup rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enclosing_nesting: Vec<String>,
    /// Source-ordered constant invalidation barriers captured during Prism
    /// ingest for statements not kept as `ControllerBodyItem::Unknown` (such as
    /// nested `module`/`class` bodies), replayed by IR passes walking `body`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_const_barriers: Vec<ScopeConstBarrier>,
}

/// Side-channel constant invalidations from a controller statement that does
/// not appear as `ControllerBodyItem::Unknown` in `Controller.body`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScopeConstBarrier {
    pub span: Span,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_names: Vec<Symbol>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<Symbol>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mutated: Vec<Symbol>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_all: bool,
}

/// An empty-bodied class beside a controller (`class X < Parent; end`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SiblingClass {
    pub name: Symbol,
    pub parent: Symbol,
    /// Span of the superclass constant path.
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub parent_span: Span,
}

/// What `layout` was declared at the controller class level.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayoutDecl {
    /// No `layout` declaration: the class keeps its parent's, as Rails'
    /// `_layout` class attribute is inherited.
    #[default]
    Inherit,
    /// A `layout` call. A later one replaces an earlier one, scope and all.
    Declared(LayoutCall),
}

/// One `layout x, only: …, except: …` call, which
/// `crate::controller_layout` resolves as Rails' `_write_layout_method`
/// does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutCall {
    pub value: LayoutValue,
    /// `only:` / `except:`, scoped like a filter's. Outside them an
    /// action takes the default lookup, not no layout: campfire's
    /// `layout false, only: :index` leaves `show` its layout.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<Symbol>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<Symbol>,
    /// Whether `only:` was given: Rails' `only: []` matches no action,
    /// where no `only:` leaves every action to `except:`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub only_present: bool,
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub span: Span,
}

/// The argument of a `layout` call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayoutValue {
    /// `layout "foo"`: the template `layouts/foo`.
    Name { name: Symbol },
    /// `layout :foo`: Rails calls the method `foo` on each render.
    Method { name: Symbol },
    /// `layout false`: no layout.
    None,
    /// `layout nil`: the default lookup, `layouts/<controller_path>`
    /// and then the parent's layout.
    Default,
    /// A Proc or any other computed value.
    Computed,
}

impl LayoutCall {
    /// Whether the call applies to `action` (Rails' `_conditional_layout?`).
    pub fn applies_to(&self, action: &str) -> bool {
        if self.only_present || !self.only.is_empty() {
            return self.only.iter().any(|a| a.as_str() == action);
        }
        !self.except.iter().any(|a| a.as_str() == action)
    }
}

impl LayoutDecl {
    pub fn is_inherit(&self) -> bool {
        matches!(self, LayoutDecl::Inherit)
    }
}

impl Controller {
    pub fn filters(&self) -> impl Iterator<Item = &Filter> {
        self.body.iter().filter_map(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => Some(filter),
            _ => None,
        })
    }

    pub fn actions(&self) -> impl Iterator<Item = &Action> {
        self.body.iter().filter_map(|item| match item {
            ControllerBodyItem::Action { action, .. } => Some(action),
            _ => None,
        })
    }

    pub fn actions_mut(&mut self) -> impl Iterator<Item = &mut Action> {
        self.body.iter_mut().filter_map(|item| match item {
            ControllerBodyItem::Action { action, .. } => Some(action),
            _ => None,
        })
    }

    /// The class-side methods (`def self.x`, `class << self` defs).
    pub fn class_methods(&self) -> impl Iterator<Item = &MethodDef> {
        self.body.iter().filter_map(|item| match item {
            ControllerBodyItem::ClassMethod { method, .. } => Some(method),
            _ => None,
        })
    }

    pub fn class_methods_mut(&mut self) -> impl Iterator<Item = &mut MethodDef> {
        self.body.iter_mut().filter_map(|item| match item {
            ControllerBodyItem::ClassMethod { method, .. } => Some(method),
            _ => None,
        })
    }
}

/// The two method forms admitted by finite class configuration, plus
/// `ClassAttribute`: a Concern class method copied onto its includer
/// that reads or writes a `class_attribute` (`ingest::class_attribute`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassConfigurationRole {
    Writer,
    Reader,
    ClassAttribute,
}

/// One statement inside a controller class body, in source order.
/// Same rationale as `ModelBodyItem`: known forms get typed variants,
/// everything else falls through to `Unknown` for faithful re-emission.
/// `PrivateMarker` is a zero-payload marker for the bare `private`
/// keyword — methods following it in source are private by Ruby's
/// visibility rules; the marker carries the position, not the
/// visibility of individual actions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum ControllerBodyItem {
    Filter {
        filter: Filter,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    Action {
        action: Action,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    /// A finite Concern configuration method, never a routed action.
    ClassMethod {
        method: MethodDef,
        /// Finite macro carrier and storage slot.
        /// Used to infer a shared method contract without sharing values.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_slot: Option<(ClassId, Symbol)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_role: Option<ClassConfigurationRole>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    /// A finite configuration macro's class-instance-variable write.
    /// Kept separate from instance state and from unrecognized DSL calls.
    ClassIvarInit {
        expr: Expr,
        carrier: ClassId,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    PrivateMarker {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
    Unknown {
        expr: Expr,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<Comment>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        leading_blank_line: bool,
    },
}

impl ControllerBodyItem {
    pub fn leading_comments(&self) -> &[Comment] {
        match self {
            Self::Filter { leading_comments, .. }
            | Self::Action { leading_comments, .. }
            | Self::ClassMethod { leading_comments, .. }
            | Self::ClassIvarInit { leading_comments, .. }
            | Self::PrivateMarker { leading_comments, .. }
            | Self::Unknown { leading_comments, .. } => leading_comments,
        }
    }

    pub fn leading_comments_mut(&mut self) -> &mut Vec<Comment> {
        match self {
            Self::Filter { leading_comments, .. }
            | Self::Action { leading_comments, .. }
            | Self::ClassMethod { leading_comments, .. }
            | Self::ClassIvarInit { leading_comments, .. }
            | Self::PrivateMarker { leading_comments, .. }
            | Self::Unknown { leading_comments, .. } => leading_comments,
        }
    }

    pub fn leading_blank_line(&self) -> bool {
        match self {
            Self::Filter { leading_blank_line, .. }
            | Self::Action { leading_blank_line, .. }
            | Self::ClassMethod { leading_blank_line, .. }
            | Self::ClassIvarInit { leading_blank_line, .. }
            | Self::PrivateMarker { leading_blank_line, .. }
            | Self::Unknown { leading_blank_line, .. } => *leading_blank_line,
        }
    }

    pub fn set_leading_blank_line(&mut self, v: bool) {
        match self {
            Self::Filter { leading_blank_line, .. }
            | Self::Action { leading_blank_line, .. }
            | Self::ClassMethod { leading_blank_line, .. }
            | Self::ClassIvarInit { leading_blank_line, .. }
            | Self::PrivateMarker { leading_blank_line, .. }
            | Self::Unknown { leading_blank_line, .. } => *leading_blank_line = v,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    pub kind: FilterKind,
    pub target: Symbol,
    /// Span of the `:target` symbol in the declaration
    /// (`before_action :set_room`) — the reference find-references
    /// counts for the method. Synthetic for filters the lowerings or
    /// a concern splice synthesize without a source token.
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub target_span: Span,
    /// The concern module this filter was DECLARED in, when it reached
    /// the controller through an `include` (`splice_concerns_into_
    /// controllers` sets it as it copies the module's `included do`
    /// filters into the including controller's body). `None` for a
    /// filter written in the controller itself. Provenance the chain
    /// resolution reports as `defined_in`, and the reason the splice can
    /// own the copy without analyze having to redo it
    /// ([[feedback_self_describing_ir]]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_concern: Option<ClassId>,
    pub only: Vec<Symbol>,
    pub except: Vec<Symbol>,
    /// Surface style of `only: [...]` — brackets (`[:a, :b]`) vs
    /// `%i[a b]`. Only meaningful when `only` is non-empty.
    #[serde(default)]
    pub only_style: crate::expr::ArrayStyle,
    /// Surface style of `except: [...]`. Only meaningful when
    /// `except` is non-empty.
    #[serde(default)]
    pub except_style: crate::expr::ArrayStyle,
    /// Symbol-form `if:` guard (`before_action :set_account, if:
    /// :account_required?` → `account_required?`). The condition is a
    /// runtime predicate the static chain can't evaluate, so analyze
    /// seeds the filter's ivars regardless — it's carried for
    /// consumers that present the chain (traceroute hops show the
    /// guard verbatim). Lambda/proc conditions are not captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_cond: Option<Symbol>,
    /// Symbol-form `unless:` guard. Same carriage rules as `if_cond`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_cond: Option<Symbol>,
    /// Lambda/proc-form `if:` guard (`before_action :x, if: -> {
    /// Rails.env.development? }`) — the lambda's BODY expression, so the
    /// synthesized dispatch chain can guard the filter call at request
    /// time (lobsters gates dev-only filters this way; dropping the
    /// guard ran them unconditionally).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_cond_expr: Option<Expr>,
    /// Lambda/proc-form `unless:` guard body, negated at the call site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_cond_expr: Option<Expr>,
    /// An `if:`/`unless:` whose value ingest could not read (a constant, a
    /// callable object): an ingest gap, and under survey the dispatch
    /// chain still calls the filter unguarded. Analysis that relies on a
    /// filter running treats it as guarded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread_guard: bool,
    /// An options container ingest could not decode completely. It may
    /// hide scope or ordering as well as a guard, so replay cannot place
    /// this callback's writes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread_options: bool,
    /// Distinguishes `only: []` (no actions) from an absent `only:`.
    /// Kept separately so existing consumers of `only` retain their contract.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub only_present: bool,
    /// The whole call for a block-form filter — `before_action do … end`
    /// as one `Send` with its block — so a chain entry synthesized for
    /// it can be located (the trace's `file:line`) and named. Never set
    /// on a body item: block-form filters stay `Unknown` in controller
    /// bodies (lowered by `ingest::controller::lambda_filter_target`);
    /// this rides only on the entries `build_sourced_filter_chain`
    /// synthesizes from them and on the concern-side capture the splice
    /// turns back into `Unknown`s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<Expr>,
    /// `prepend_before_action` rather than `before_action` — Rails
    /// moves the callback to the HEAD of the whole chain, ahead of
    /// every inherited filter too, not just this controller's own
    /// (`ActiveSupport::Callbacks::CallbackChain#insert` unshifts a
    /// `prepend: true` entry). `recent_documents_filters.rb` reaches
    /// for it for exactly that reason: "so it happens ahead of the
    /// inherited validation callback." `prepend_around_action` sets it
    /// on an `Around` filter the same way. `false` for the ordinary
    /// filters; only meaningful on a `Before` or `Around` filter —
    /// `build_filter_preamble` is where the hoist happens.
    #[serde(default)]
    pub prepend: bool,
    /// `protect_from_forgery with:` — what Rails does with a request that fails the check (`:exception`,
    /// `:null_session`, `:reset_session`); a bare `protect_from_forgery` is `:null_session`. `None` on every other filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forgery_strategy: Option<Symbol>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    Before,
    Around,
    After,
    /// `skip_before_action`.
    Skip,
    /// `skip_around_action` — narrows around filters only, as each
    /// `skip_*` narrows its own kind in Rails.
    SkipAround,
    /// `skip_after_action` (lobsters' LoginController keeps its session
    /// cookie this way).
    SkipAfter,
}

impl FilterKind {
    /// Any of the three `skip_*` declarations.
    pub fn is_skip(&self) -> bool {
        matches!(self, FilterKind::Skip | FilterKind::SkipAround | FilterKind::SkipAfter)
    }

    /// The kind of filter a skip removes; `None` for a filter itself.
    pub fn skipped_kind(&self) -> Option<FilterKind> {
        match self {
            FilterKind::Skip => Some(FilterKind::Before),
            FilterKind::SkipAround => Some(FilterKind::Around),
            FilterKind::SkipAfter => Some(FilterKind::After),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub name: Symbol,
    pub params: Row,
    /// Optional positional params with their default-value exprs, in
    /// declaration order (after the required `params`). Preserved so a
    /// helper method's emitted signature matches the source — e.g.
    /// `def get_from_cache(opts = {})` — rather than dropping the params
    /// and crashing the body that still reads them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opt_params: Vec<(Symbol, Expr)>,
    /// Keyword params with their default-value exprs (`None` for a
    /// required one), in declaration order. Same reason as
    /// `opt_params`, and the same bug when they are missing: a helper
    /// emitted as `def label_for` while its own call site still passes
    /// `label_for(code:, upcase:)` raises `ArgumentError` the first
    /// time the action runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kw_params: Vec<(Symbol, Option<Expr>)>,
    /// The keyword-rest parameter name (`def f(**options)`), if any.
    /// Emitted as `**options` after the keywords; a concern spliced
    /// into a controller keeps it instead of turning it into a required
    /// positional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kwrest_param: Option<Symbol>,
    /// The captured block parameter name (`def f(&block)`), if the method
    /// names its block. Occupies the `def`-site `&`-slot, distinct from
    /// the positional `params`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_param: Option<Symbol>,
    /// The positional rest (`def f(*keys)`), after the optionals. An
    /// anonymous `*` the body never forwards binds a generated name (see
    /// `ingest::forwarding`); one it forwards is refused at ingest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_param: Option<Symbol>,
    /// Anonymous keyword forwarding (`def f(**)`) or full forwarding
    /// (`def f(...)`). Neither binds a local; the body forwards it as
    /// `ExprNode::ForwardKeywords` / `ExprNode::ForwardArgs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anonymous_formal: Option<AnonymousFormal>,
    /// Span of the action's name token in its `def` header — see
    /// [`MethodDef::name_span`].
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub name_span: Span,
    pub body: Expr,
    pub renders: RenderTarget,
    pub effects: EffectSet,
}

impl Action {
    /// The `def`'s formals as `MethodDef` params, in Ruby's declaration
    /// order: required, optional, `*rest`, keywords, `**rest`, then the
    /// anonymous `**` / `...`. THE ONE PLACE the controller lowering, the
    /// call-site shape and the forwarding checks read an action's
    /// signature from, so the three agree.
    pub fn formal_params(&self) -> Vec<Param> {
        let mut params: Vec<Param> =
            self.params.fields.keys().map(|n| Param::positional(n.clone())).collect();
        for (n, default) in &self.opt_params {
            params.push(Param::with_default(n.clone(), default.clone()));
        }
        if let Some(n) = &self.rest_param {
            params.push(Param::rest(n.clone()));
        }
        for (n, default) in &self.kw_params {
            params.push(Param::keyword(n.clone(), default.clone()));
        }
        if let Some(n) = &self.kwrest_param {
            let mut p = Param::keyword(n.clone(), None);
            p.rest = true;
            params.push(p);
        }
        params.extend(self.anonymous_formal.map(AnonymousFormal::into_param));
        params
    }
}

/// A nameless declaration in a `def`'s keyword-rest slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnonymousFormal {
    /// `def f(...)`.
    Forwarding,
    /// `def f(**)`.
    KeywordRest,
}

impl AnonymousFormal {
    pub fn into_param(self) -> Param {
        match self {
            Self::Forwarding => Param::forwarding(),
            Self::KeywordRest => {
                // Empty is a nameless declaration, never a legal binding.
                let mut param = Param::keyword("".into(), None);
                param.rest = true;
                param
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderTarget {
    Template { name: Symbol, formats: Vec<Symbol> },
    Redirect { to: Expr },
    Json { value: Expr },
    Head { status: u16 },
    Inferred,
}

// Routes ----------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RouteTable {
    pub entries: Vec<RouteSpec>,
    /// `direct :name do |…| … end` — a custom URL helper, not a route.
    /// It adds nothing to the dispatch table; it names a
    /// `<name>_path`/`_url` builder whose body is arbitrary Ruby. Kept
    /// beside `entries` rather than in them because no `RouteSpec`
    /// variant can hold a body, and the flattener must not see it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_helpers: Vec<DirectHelper>,
    /// `root to: redirect("/scan")` / `get "/admin", to: redirect("/x")`
    /// — the routes that answer a literal redirect.
    ///
    /// Kept beside `entries` because `RouteSpec` needs no Redirect
    /// variant for them and a dozen emitters need no new route kind: a
    /// synthesized controller action serves the redirect with an
    /// ordinary `redirect_to`, and the entry beside it is an ordinary
    /// `Explicit` route pointing at that action. It is the shape an app
    /// writes by hand when it wants the same thing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirects: Vec<RedirectRoute>,
    /// Recovered route omissions stay errors in the normal diagnostic stream,
    /// so callers can inspect supported siblings without claiming full support.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<crate::diagnostic::Diagnostic>,
    /// `root to: …, protocol: …`: the helper stem whose route sets the protocol its `_url` builds, and the option's
    /// span. Not modeled: a `_url` call that leaves the protocol to the route is reported (`analyze::diagnostics`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub url_protocols: Vec<(String, crate::span::Span)>,
}

/// One `to: redirect(...)` route, as the action synthesized for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RedirectRoute {
    /// The action name on the synthesized controller, derived from the
    /// path so the emitted method reads as what it serves.
    pub action: Symbol,
    /// Where it sends the client: the literal path as written, or a
    /// block expression that evaluates to a string.
    pub location: String,
    /// Set when `location` is already Ruby source for the redirect
    /// target, not a literal path containing `%{param}` placeholders.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub location_is_expression: bool,
    /// Rails' `redirect` answers 301 unless the call says otherwise.
    pub status: u16,
    /// `redirect(path: "/login")`, not `redirect("/login")`. Rails keeps
    /// the request query string on the options form and drops it on the
    /// positional form.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_query: bool,
}

/// A `direct` custom URL helper.
///
/// Rails calls the block with the helper's arguments PLUS a trailing
/// options hash, always — `fresh_account_logo_path` invokes
/// `direct :fresh_account_logo do |options|` with `({})`, and
/// `fresh_user_avatar_path(user)` invokes
/// `direct :fresh_user_avatar do |user, options|` with `(user, {})`.
/// So the last block parameter is the options hash and the rest are the
/// helper's real parameters; the lowering gives the options param a `{}`
/// default, which is what makes the no-argument call sites work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DirectHelper {
    /// Helper stem — `fresh_user_avatar`, yielding `fresh_user_avatar_path`.
    pub name: Symbol,
    /// Block parameters in declaration order; the last is the options
    /// hash (see above). Empty is possible and means the block takes
    /// only the options hash implicitly — not a shape the corpus writes.
    pub params: Vec<Symbol>,
    /// The block body, which evaluates to a `route_for` call.
    pub body: Expr,
}

/// How a custom route nested inside a `resources` block attaches to the
/// parent resource — the Rails member/collection/child distinction, which
/// decides the id segment the flattener prepends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceScope {
    /// A bare verb declared directly in the `resources` block (Rails
    /// nests it under the parent's `/:<singular>_id`, e.g.
    /// `post "upvote"` in `resources :stories` → `/stories/:story_id/upvote`),
    /// or any non-member/collection route. The conservative default.
    #[default]
    Nested,
    /// Declared inside `member do … end` — acts on one record, nested
    /// under the resource's own `/:id` (`/comments/:id/reply`).
    Member,
    /// Declared inside `collection do … end` — acts on the whole
    /// collection, no id segment (`/photos/search`).
    Collection,
    /// Declared inside `new do … end` or `on: :new` — acts on a record
    /// not saved yet, under the resource's `/new` (`/replies/new/preview`).
    New,
}

impl ResourceScope {
    pub fn is_nested(&self) -> bool {
        matches!(self, ResourceScope::Nested)
    }
}

/// Surface forms of a routes.rb entry. Preserves source structure so
/// `resources :articles do ... end` round-trips byte-for-byte; a downstream
/// target emitter that needs concrete routes expands via [`RouteSpec::expand`].
/// The `constraints` key of a route's requirement on its `(.:format)`
/// extension (`constraints: { format: /csv|json/ }`, `format: false`).
/// Kept apart from `format`, which there is the route's forced response
/// format (`format: "rss"`, `defaults: { format: :json }`): Rails keeps a
/// requirement and a default apart, and a requirement forces nothing on
/// a request that sends no extension. Not a name a path param can take.
pub const FORMAT_REQUIREMENT: &str = "(.:format)";

/// The `FORMAT_REQUIREMENT` value of `format: false`: no extension is
/// accepted. Not a regex source; the route lowering knows it by name.
pub const FORMAT_NONE: &str = "";

/// Internal constraint key tracking whether an explicit `format:` option
/// disabled (`"true"`) or re-enabled (`"false"`) the `(.:format)` extension
/// segment, kept separate from `FORMAT_REQUIREMENT` (`constraints: { format:
/// /.../ }`) so a child regex constraint cannot override an enclosing
/// `format: false`.
pub const FORMAT_DISABLED: &str = "(.:format:disabled)";

/// Internal constraint key carrying the raw Ruby source of an inline Rack
/// lambda route endpoint (`to: ->(env) { ... }`). Strict targets still treat
/// the route as refused (`UNMODELED_ENDPOINT_CONTROLLER`); CRuby/JRuby can
/// dispatch the Rack lambda directly.
pub const RACK_ENDPOINT_SOURCE: &str = "(rack_endpoint_source)";

// Schema-v1 scope defaults were strings before their source spans were kept.
fn deserialize_scope_defaults<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<IndexMap<Symbol, (String, Span)>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum DefaultValue {
        Spanned((String, Span)),
        Legacy(String),
    }
    let defaults = IndexMap::<Symbol, DefaultValue>::deserialize(deserializer)?;
    Ok(defaults.into_iter().map(|(key, value)| {
        let value = match value {
            DefaultValue::Spanned(value) => value,
            DefaultValue::Legacy(value) => (value, Span::synthetic()),
        };
        (key, value)
    }).collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RouteSpec {
    /// A source-proven in-app Rack endpoint. It has prefix semantics rather
    /// than a controller action's segment/format matching semantics.
    RackMount {
        target: ClassId,
        path: String,
        span: Span,
    },
    /// Direct verb call: `get "/path", to: "controller#action"[, as: :name]`.
    /// The explicit form is the only one that can express arbitrary paths
    /// and custom constraints.
    Explicit {
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        defaults: IndexMap<Symbol, (Literal, Span)>,
        method: HttpMethod,
        path: String,
        controller: ClassId,
        action: Symbol,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_name: Option<Symbol>,
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        constraints: IndexMap<Symbol, String>,
        /// How this route nests under an enclosing `resources` block.
        /// Set when the route is declared inside a `member do`/
        /// `collection do` wrapper; `Nested` (the default) covers a bare
        /// verb declared directly in the block and any other case.
        #[serde(default, skip_serializing_if = "ResourceScope::is_nested")]
        scope: ResourceScope,
        /// Written as an action symbol (`get :index`) rather than a path
        /// string (`get "index"`). Rails derives a symbol's path from the
        /// action, and a canonical action (`index`, `create`, `new`,
        /// `show`, `update`, `destroy`) on a member or collection scope
        /// adds no segment: `collection { get :index }` is the
        /// collection's own path, where `get "index"` is `…/index`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        action_symbol: bool,
        #[serde(default, skip_serializing_if = "Span::is_synthetic")]
        span: Span,
    },
    /// `root "controller#action"` — shorthand for `GET /` routed to the
    /// given target. Helper name defaults to `{prefix}root`; `as:`
    /// overrides via [`Self::Root::as_name`].
    Root {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_name: Option<Symbol>,
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        constraints: IndexMap<Symbol, String>,
        #[serde(default, skip_serializing_if = "Span::is_synthetic")]
        span: Span,
    },
    /// `resources :name [, only: [...]] [, except: [...]] [do ... end]`.
    /// `only` and `except` are empty-on-default (an empty `only` means
    /// "all seven standard actions," matching Rails' behavior). Nested
    /// blocks hold any entries declared inside the `do ... end`, typically
    /// further `resources` calls. `singular` marks `resource :name`:
    /// no `index`, no `:id` path segment, but the controller is still
    /// the *plural* class (Rails' `resource :profile` →
    /// `ProfilesController`).
    Resources {
        name: Symbol,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        only: Vec<Symbol>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        except: Vec<Symbol>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        nested: Vec<RouteSpec>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        singular: bool,
        /// `resources :mails, as: "mod_mails"` — renames the route
        /// HELPERS only; the path still comes from `name` (`/mails`).
        /// Kept separate from `name` for exactly that reason: folding it
        /// in would move the path too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_name: Option<Symbol>,
        /// `resources :messages, controller: "messages/by_bots"` — the
        /// controller the actions dispatch to, in Rails' `dir/name`
        /// spelling. Like `as:` this moves ONE thing and leaves the
        /// others: the path is still `/messages` and the helpers are
        /// still `message`/`messages`; only the class changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        controller: Option<String>,
        /// `to: "trends#articles"`: the action every route of the resource dispatches to, with
        /// `controller` taking the part before `#`, as Rails passes `to:` to each route.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<Symbol>,
        /// `resources :tasks, param: :task_id` — the name of the
        /// member segment. Rails binds `/tasks/:task_id` instead of
        /// `/tasks/:id`, and the controller reads `params[:task_id]`;
        /// a child nested under it sees `:task_task_id`
        /// (`<singular>_<param>`, the same rule that makes the default
        /// `:task_id`). Dropping it (#84) left the path binding `:id`
        /// while the lowered action read a param nothing set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        param: Option<Symbol>,
        /// `resources :parts, path: "components"` — the URL segment,
        /// in place of the name. The opposite of `as:`: only the path
        /// moves; the helpers (`parts_path`) and the controller
        /// (`PartsController`) still come from `name`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Per-param regex restrictions inherited from an enclosing
        /// `constraints(id: /.../) do … end` block (propagated at
        /// ingest; see `merge_outer_constraints`). Applies to whichever
        /// standard action's path carries the matching param name — in
        /// practice `id`, so `show`/`edit`/`update`/`destroy` but not
        /// `index`/`new`/`create`. Rails also accepts a `resources
        /// :x, constraints: { id: /.../ }` kwarg directly; that inline
        /// spelling is not parsed yet (a separate, pre-existing gap),
        /// only the block form this field carries.
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        constraints: IndexMap<Symbol, String>,
        /// `resource :registration, path_names: { new: "sign_up" }` (devise's): the URL segment of
        /// the `new` and `edit` actions, in place of the action name (`/users/sign_up`).
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        path_names: IndexMap<Symbol, String>,
        /// Not a `Shallow` around the resource: Rails nests it under its parent before `shallow: false` takes effect.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shallow: Option<bool>,
    },
    /// `shallow do … end`, and the body of a `scope shallow: true` / `false`.
    Shallow { on: bool, entries: Vec<RouteSpec> },
    /// `namespace :admin do … end` / `scope … do … end` — a routing
    /// scope wrapping nested entries. `namespace :x` is `scope` with
    /// all three facets set to `x`; `scope module: :web` sets only
    /// `module`. Composition happens in the flattener: `path`
    /// prepends a URL segment, `module` prefixes the controller class
    /// namespace, `as_prefix` prefixes route-helper names.
    Scope {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        module: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_prefix: Option<String>,
        /// `scope defaults: { user_id: "me" }` — a value Rails fills in
        /// for a dynamic segment the caller omits. It shapes the HELPER
        /// SIGNATURE, not just the request: campfire's `resource :profile`
        /// under this scope is `/users/:user_id/profile`, and Rails'
        /// `user_profile_path` takes NO argument because the default
        /// supplies the segment.
        #[serde(default, skip_serializing_if = "IndexMap::is_empty", deserialize_with = "deserialize_scope_defaults")]
        defaults: IndexMap<Symbol, (String, Span)>,
        /// `nested do … end` — Rails' explicit form of the nesting a
        /// `resources` block applies to a child `resources`/verb call
        /// automatically. `scope` is NOT one of the calls that gets it,
        /// so campfire's `nested { scope path: ":bot_key" { … } }` is
        /// the only way to land a scope segment INSIDE the parent's
        /// `/rooms/:room_id`. Set here, the flattener materializes the
        /// pending parent nesting into this scope's path/name prefix
        /// before applying `path`/`as_prefix`, which is what puts
        /// `:bot_key` after `:room_id` rather than in front of `/rooms`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        nest: bool,
        /// Keep routes dispatchable without exporting their helper names
        /// into the enclosing application. Isolated engine helpers belong
        /// to the engine's mounted proxy, which this runtime does not model.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        suppress_helpers: bool,
        /// An isolated engine's routes under the path it is mounted at: Rails
        /// joins the mount's script name and the engine's own `/`, so its
        /// root's helper keeps the trailing slash a scope's root drops.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mount: bool,
        /// Set when the scope is written inside a `member do … end` /
        /// `collection do … end` block: Rails keeps that scope level, so
        /// the scope's `path` lands AFTER the resource's own segment
        /// (`collection { scope :approvals { post :approve } }` is
        /// `/extensions/approvals/approve`, named `approve_extensions`),
        /// and a `resources` inside it nests under that segment.
        #[serde(default, skip_serializing_if = "ResourceScope::is_nested")]
        within: ResourceScope,
        entries: Vec<RouteSpec>,
    },
    /// A call to a routing method a gem adds to the mapper (doorkeeper's `use_doorkeeper`), kept where it
    /// is written until its body can run against the expanded program (`ingest::gem_routes`). None
    /// survives ingest: each becomes the scope of the routes it draws, or is dropped and reported.
    Deferred {
        call: crate::expr::Expr,
        span: Span,
        /// An enclosing `constraints` block's, applied to what it draws once it is drawn.
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        constraints: IndexMap<Symbol, String>,
    },
    /// Routes a gem's routing method draws under a scope it sets for itself (devise's
    /// `with_devise_exclusive_scope`): they take none of the enclosing scopes' path, module or name.
    Exclusive { entries: Vec<RouteSpec> },
    /// Routes a request constraint guards (`constraints: ->(req) { … }`, `constraints(SomeGuard.new) do … end`):
    /// a request it refuses goes on to the routes after them, as Rails' router does.
    Guarded { guard: crate::expr::Expr, entries: Vec<RouteSpec> },
}

/// One `get "/path", to: "c#a"` entry. Kept as a standalone struct so
/// call sites that want the flat record (tests, downstream emitters) can
/// still destructure one without going through the `RouteSpec` variant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub method: HttpMethod,
    pub path: String,
    pub controller: ClassId,
    pub action: Symbol,
    pub as_name: Option<Symbol>,
    pub constraints: IndexMap<Symbol, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
    Any,
}

// Views -----------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub name: Symbol,
    pub format: Symbol,
    pub locals: Row,
    pub body: Expr,
    /// Rails strict-locals declaration from a leading `<%# locals:
    /// (comment:, was_merged: false, …) -%>` header, in declaration
    /// order. Each entry is a KEYWORD `Param` — required (`comment:`)
    /// or defaulted (`was_merged: false`), NEVER including a trailing
    /// `**kwrest` parameter. When present it fixes the partial's signature
    /// exactly (the render call sites bind by name), superseding the
    /// convention-inferred record arg + closure. `None` for the
    /// overwhelmingly common headerless partial/view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_locals: Option<Vec<Param>>,
    /// Trailing `**kwrest` catch-all name from a `<%# locals: (..., **attrs) %>`
    /// header, if declared. Stored separately from `strict_locals` so named
    /// locals and keyword-rest capture are never conflated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_kwrest: Option<Symbol>,
    /// Parse-time header-declared named strict-local names (cloned with
    /// copies and updated when `form_record_lists` replaces a header local).
    /// Distinguishes user-declared required locals (which use `.fetch(:name)`
    /// on Ruby-family `**kwrest` splats) from compiler-injected synthetic
    /// locals (`_rh_rec`, `yield_body`, `__<f>_object`/`_name`/`_index`,
    /// `__yieldK_*`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_strict_locals: Vec<Symbol>,
    /// Ingested for the analyzer only: a template whose Ruby the type
    /// checks and the IDE should see, but which no emitter renders. No
    /// ingest sets it today (a mailer's `.text.erb` renders, through
    /// `lower::mailer_templates`).
    /// `session::analyze_and_lower` drops them before lowering;
    /// `check`, the LSP and the MCP keep them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub analysis_only: bool,
    /// The locals a broadcast gave this partial by a call that `broadcast_calls::records` has since written out: the
    /// partial's parameters are read off the calls, and that one no longer names it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broadcast_locals: Vec<String>,
    /// A broadcast hands this partial something that is no record under its record's name (`locals: { message: "hello" }`), so
    /// the parameter is not the model's alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any_record: bool,
    /// A `.jbuilder` template: its body is `json.*` DSL Ruby, lowered by
    /// `jbuilder_to_library`, not `_buf` text. Format alone can't say so
    /// any more — a `.json.erb` (campfire's PWA manifest) is json-format
    /// TEXT and goes through the view walker like any other template.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub jbuilder: bool,
    /// Synthesized by `lower::view_calls` (`stream_calls/_call_*` for controller
    /// `render turbo_stream:` calls, `test_calls/_call_*` for `ActionView::TestCase`
    /// helper calls). Real app templates — even if an app has a directory named
    /// `app/views/stream_calls/` or `app/views/test_calls/` — keep this `false`
    /// so template HTML-escaping and directory lookup prefixes are never keyed
    /// off a folder name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic_view_call: bool,
}

impl View {
    /// Every local name declared by a `<%# locals: (...) %>` header,
    /// including a trailing `**kwrest` parameter if present.
    pub fn strict_local_names(&self) -> impl Iterator<Item = &Symbol> {
        self.strict_locals
            .iter()
            .flatten()
            .map(|p| &p.name)
            .chain(self.strict_kwrest.iter())
    }

    /// The other files a template Rails picks by locale renders from:
    /// `ingest::locale_templates` makes `show.en.html.erb` and
    /// `show.de.html.erb` one view, whose body (the default locale's
    /// file) holds each other locale's statements as an arm of a `case`.
    pub fn variant_files(&self) -> Vec<crate::span::FileId> {
        let mut out = Vec::new();
        let ExprNode::Seq { exprs } = &*self.body.node else { return out };
        for e in exprs {
            let ExprNode::Case { arms, .. } = &*e.node else { continue };
            for arm in arms {
                let file = arm.body.span.file;
                if file != self.body.span.file && !arm.body.span.is_synthetic() && !out.contains(&file) {
                    out.push(file);
                }
            }
        }
        out
    }
}

// Tests -----------------------------------------------------------------

/// A Ruby test file (typically `test/models/*_test.rb`). One class per
/// file, containing a sequence of `test "description" do ... end`
/// declarations. `target` is the class under test, inferred from the
/// test class's name by stripping a `Test` suffix — e.g.
/// `ArticleTest` → `Article`. `None` when the stripped name doesn't
/// match any model in the app, in which case the tests are still
/// ingested but typed emission will need the user to point at the
/// right target.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TestModule {
    pub name: ClassId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ClassId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ClassId>,
    pub tests: Vec<Test>,
    /// Body of `setup do ... end` or `def setup; ...; end`, if
    /// present. The lowerer inlines this at the start of each test
    /// method so the body-typer's Seq walk picks up ivar
    /// assignments (`@article = articles(:one)`) before the test's
    /// body runs. Mirror of the controller filter-inlining pattern.
    /// `None` when the test class has no setup hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Expr>,
    /// Classes declared inside the test class body — e.g. the
    /// framework-test pattern of `class Validatable; include
    /// ActiveRecord::Validations; end` inside `class ValidationsTest
    /// < Minitest::Test`. They're scoped to the test file in Ruby;
    /// the TS emit hoists them to file scope above the test class.
    /// Empty for the typical Rails app-test (which just calls into
    /// app/models/ and doesn't redefine classes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inner_classes: Vec<LibraryClass>,
    /// The `inner_classes` declared inside the test class's own body,
    /// by name. The rest are top-level classes: a helper class declared
    /// beside the test class in its file, or a carried module's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body_classes: Vec<ClassId>,
    /// Non-test, non-setup instance methods on the test class —
    /// helper methods like `setup_adapter_with_stub_row(id)` that
    /// the test methods invoke. Captured here so the lowerer can
    /// emit them as ordinary instance methods on the lowered test
    /// class. Empty when the file has no helpers (the typical case).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub helpers: Vec<MethodDef>,
    /// Class-body constant assignments — `TABLE = [...]`, `SCHEMA =
    /// {...}` declared at test-class scope. Lifted to file-scope
    /// `const NAME = <value>` declarations during emit so test methods
    /// can reference them as bare names (mirrors Ruby's lexical
    /// constant lookup). Empty for tests that don't declare constants
    /// inline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constants: Vec<(Symbol, Expr)>,
    /// Module includes at test-class scope — `include ActionDispatch`,
    /// `include ActionView`, `include ActionView::ViewHelpers`. The
    /// Ruby spinel emit replays them verbatim so bare-name refs
    /// (`Router`, `FormBuilder`) resolve under CRuby. The TS emit
    /// resolves the same refs via its framework-namespace
    /// import-stripper, so the field is informational only there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub includes: Vec<ClassId>,
    /// `Model.prepend(Hooks)` in the test class body, Hooks a module of
    /// `inner_classes` (one the body declared, or the one a block
    /// callback such as `Model.after_create { … }` became), as (model,
    /// module, statement) in source order. Ruby runs the statement as the
    /// class body loads, so the model keeps the module for the rest of
    /// the run. The ruby-family emit writes it after the hoisted modules;
    /// a target that cannot reopen a model from a test reports it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prepends: Vec<(ClassId, ClassId, Span)>,
    /// Set when the class derives from a base the emitted tests have no
    /// harness for: that base, resolved (or the class itself, for a
    /// reopen of a class already left out). Its body is not read, and
    /// the app ingest leaves it out with a warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unharnessed: Option<ClassId>,
    /// Top-level `load` statements (including `load ... unless defined?(Const)`)
    /// at file scope outside the test class body — e.g. script tests that load a
    /// standalone Ruby script before declaring the test class. Replayed at file
    /// scope on CRuby before the test class body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_level_loads: Vec<Expr>,
    /// Top-level `require Rails.root.join("db/migrate/...")` /
    /// `require_relative ".../db/migrate/..."` targets (root-relative
    /// paths without `.rb`) loaded by this test file. Emitted on CRuby
    /// where raw `db/migrate/*.rb` files are carried beside the tests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_requires: Vec<String>,
    /// Top-level bare gem/library `require "..."` statements written in this
    /// test file (e.g. `require "puma"`, `require "puma/server"`), excluding
    /// test-harness and Rails framework entries. Re-emitted on CRuby when the
    /// gem is available in the app's bundle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gem_requires: Vec<String>,
}

impl TestModule {
    /// Whether an instance call of `method` on this test class reaches
    /// a `def` of its own or of a test class it inherits from (among
    /// `modules`), before the framework's method of that name. A `def
    /// self.<method>` is not one: the call is sent to the test instance.
    /// The instance methods of the carried modules this class includes
    /// (`include LinkHelper` with `LinkHelper` among `inner_classes`):
    /// the class answers them as its own, as Ruby's `include` makes it.
    pub fn included_module_methods(&self) -> impl Iterator<Item = &Symbol> + '_ {
        self.inner_classes
            .iter()
            .filter(|lc| lc.is_module && self.includes.contains(&lc.name))
            .flat_map(|lc| lc.methods())
            .filter(|m| m.receiver == MethodReceiver::Instance)
            .map(|m| &m.name)
    }

    pub fn defines_instance_method(&self, modules: &[TestModule], method: &str) -> bool {
        let mut current = Some(self);
        for _ in 0..32 {
            let Some(tm) = current else { break };
            if tm.helpers.iter().any(|helper| helper.name.as_str() == method && helper.receiver == MethodReceiver::Instance) {
                return true;
            }
            if tm.included_module_methods().any(|name| name.as_str() == method) {
                return true;
            }
            current = tm.parent.as_ref()
                .and_then(|parent| modules.iter().find(|other| other.name == *parent && other.name != tm.name));
        }
        false
    }
}

/// A single `test "name" do ... end` block. `name` is the literal
/// string passed to the `test` macro; `body` is the block body.
/// Emission snake-cases `name` for the target's function-name form
/// (`creates an article` → `creates_an_article`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Test {
    pub name: String,
    pub body: Expr,
}

/// One field's value in a fixture record.
///
/// Rails renders every fixture file through ERB before handing it to
/// YAML, so a value is either a plain scalar or a piece of Ruby. Both
/// arrive here; which one a target can render is a per-target question
/// (see `LoweredFixtureValue`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FixtureValue {
    /// A YAML scalar, stringified. Emitters coerce per column type.
    Scalar(String),
    /// A `<%= … %>` tag, ingested as an expression. campfire's
    /// `created_at: <%= 1.hour.ago %>` and `password_digest: <%=
    /// password_digest %>` are the motivating shapes — neither is
    /// knowable without running Ruby, which is exactly why the value
    /// stays an expression rather than being folded at ingest.
    Ruby(Expr),
}

impl FixtureValue {
    /// The scalar text, or `None` for an expression value. Callers that
    /// only understand scalars (fixture-reference resolution, say) use
    /// this rather than matching.
    pub fn as_scalar(&self) -> Option<&str> {
        match self {
            FixtureValue::Scalar(s) => Some(s.as_str()),
            FixtureValue::Ruby(_) => None,
        }
    }
}

/// A `test/fixtures/<path>.yml` file. `name` is the Rails FIXTURE-SET
/// name — the path under `test/fixtures` with `/` replaced by `_`
/// (`articles`, `push_subscriptions`) — which is both the accessor a
/// test calls and, conventionally, the table name.
/// `records` preserves the label→fields mapping order from the source.
/// Fixture-to-fixture references (Rails's `article: one` shorthand for
/// "id of the `one` fixture in articles") are preserved verbatim as
/// scalars — the resolver is an emit-time concern.
///
/// `preamble` holds the file's non-output ERB tags (`<% … %>`) in
/// source order. campfire's `users.yml` opens with `<% password_digest
/// = BCrypt::Password.create("secret123456") %>` and then references
/// `password_digest` from four records, so the statements have to run
/// once, ahead of the inserts, in the same scope the values evaluate
/// in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fixture {
    pub name: Symbol,
    /// The same path with its separators intact and no extension —
    /// `articles`, `push/subscriptions`. Carried ALONGSIDE `name`
    /// because the two answer different questions: `name` is the
    /// accessor and the table, `path` is what `naming::classify_path`
    /// turns into the model class. A fixture in a subdirectory is
    /// NAMESPACED — `push/subscriptions.yml` loads `Push::Subscription`
    /// — and the flattened name cannot say that: singularize-camelizing
    /// it yields `PushSubscription`, a class the app does not have, and
    /// the fixture silently loads nothing. Equal to `name` for every
    /// top-level fixture.
    pub path: Symbol,
    pub records: IndexMap<Symbol, IndexMap<Symbol, FixtureValue>>,
    pub preamble: Vec<Expr>,
    /// `_fixture: model_class:` — the class the rows load, for a set
    /// whose path doesn't name it. `None` derives it from `path`.
    pub model_class: Option<Symbol>,
    /// Rows written as one `<%= ActiveStorage::FixtureSet.blob(filename:
    /// …) %>` tag rather than label → fields. Rails renders that call to
    /// the blob's whole row as JSON, after reading the file from
    /// `test/fixtures/files`, measuring it and uploading it to the
    /// service. Each label here also has an (empty) entry in `records`,
    /// so its position, and so its id, is the one Rails' file order
    /// gives it.
    #[serde(default)]
    pub file_blobs: IndexMap<Symbol, FixtureFileBlob>,
}

/// `ActiveStorage::FixtureSet.blob(filename: "reading.webp", service_name:
/// "test")`: the arguments, which are all a row needs. The rest of the
/// row (key, size, checksum, the detected content type) comes from the
/// file when the fixture loads, as it does in Rails.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FixtureFileBlob {
    /// The file under `test/fixtures/files`, and the blob's `filename`.
    pub filename: String,
    /// `service_name:`, when the call passes one.
    pub service_name: Option<String>,
    /// `content_type:`, when the call passes one; it overrides the
    /// detected type, as Rails' `assign_attributes` after `unfurl` does.
    pub content_type: Option<String>,
}

impl Fixture {
    /// The loader and fixture-accessor typing must name the same model.
    pub(crate) fn class_id(&self) -> ClassId {
        let name = match &self.model_class {
            Some(class) => class.as_str().trim_start_matches("::").to_string(),
            None => crate::naming::classify_path(self.path.as_str()),
        };
        ClassId(Symbol::from(name.as_str()))
    }

    /// Fixture accessors and row loading share this model identity. Unknown
    /// models stay gradual instead of claiming a nonexistent class.
    pub(crate) fn accessor_signature(&self, models: &[Model]) -> Ty {
        let class = self.class_id();
        let class_norm = class.0.as_str().trim_start_matches("::");
        let resolved = models
            .iter()
            .find(|model| model.name.0.as_str().trim_start_matches("::") == class_norm)
            .or_else(|| {
                if self.model_class.is_some() {
                    return None;
                }
                let mut matches = models.iter().filter(|m| {
                    !crate::lower::model_to_library::markers::is_abstract_class(m)
                        && m.table.0 == self.name
                });
                match (matches.next(), matches.next()) {
                    (Some(only), None) => Some(only),
                    _ => None,
                }
            });
        let ret = resolved
            .map(|model| Ty::Class { id: model.name.clone(), args: vec![].into() })
            .unwrap_or(Ty::Untyped);
        Ty::Fn(Box::new(FnTy {
            params: vec![crate::ty::Param {
                name: Symbol::from("name"),
                ty: Ty::Sym.into(),
                kind: crate::ty::ParamKind::Required,
            }].into(),
            block: None,
            ret: std::sync::Arc::new(ret),
            effects: EffectSet::pure(),
        }))
    }
}

/// An enum whose every stored value is an integer: its reader answers the label.
pub fn enum_reads_label(model: &Model, column: &Symbol) -> bool {
    model.enums.get(column).is_some_and(|m| enum_mapping_reads_label(m))
}

// Not every string mapping: one whose labels are its values (`%w[…].index_by(&:itself)`) reads the column as it is.
// One `nil` value is the label of a NULL column (`unknown: nil`): Rails' `EnumType#deserialize` is `mapping.key(value)`.
pub fn enum_mapping_reads_label(m: &[(String, crate::expr::Literal)]) -> bool {
    use crate::expr::Literal;
    let nils = m.iter().filter(|(_, v)| matches!(v, Literal::Nil)).count();
    let m: Vec<&(String, Literal)> = m.iter().filter(|(_, v)| !matches!(v, Literal::Nil)).collect();
    // A mapping of the `nil` entry alone (`{ unknown: nil }`) reads its label too:
    // NULL is `"unknown"`, and a stored value no label names reads as nil.
    if nils == 1 && m.is_empty() {
        return true;
    }
    nils <= 1
        && !m.is_empty()
        && (m.iter().all(|(_, v)| matches!(v, Literal::Int { .. }))
            || (m.iter().all(|(_, v)| matches!(v, Literal::Str { .. }))
                && (nils == 1 || m.iter().any(|(l, v)| !matches!(v, Literal::Str { value } if value == l)))))
}

/// The label an enum mapping gives a NULL column (`unknown: nil`), if any.
pub fn enum_nil_label(m: &[(String, crate::expr::Literal)]) -> Option<&str> {
    m.iter().find(|(_, v)| matches!(v, crate::expr::Literal::Nil)).map(|(l, _)| l.as_str())
}

/// A class-body (or `class << self`) `if` / `elsif` / `else` or `unless`
/// / `else` whose branches hold only method definitions:
///
/// ```ruby
/// class << self
///   if Rails.env.test?
///     def diagnostic_sampling = "test"
///   else
///     def diagnostic_sampling = "other"
///   end
/// end
/// ```
///
/// Ruby evaluates the condition when the body runs, at load time, and
/// only the selected branch defines its methods. Every branch's methods
/// are ordinary entries of `LibraryClass::methods`, so analysis types
/// each of them; this record says which branch each belongs to. The Ruby
/// family writes the conditional around them, where its first member
/// stands, so the selected branch defines the method as in the source.
/// Other targets refuse the class by name: they would define every
/// branch's methods, the last one winning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConditionalDefinitions {
    /// The whole `if` / `unless` statement.
    pub span: Span,
    /// `unless`: the first branch runs when its condition is falsy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub negated: bool,
    /// The branches in source order: `if`, each `elsif`, then `else`
    /// (no condition). A branch that defines nothing is kept, so the
    /// emitted conditional selects what the source selects.
    pub arms: Vec<ConditionalArm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConditionalArm {
    /// `None` for the `else` branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<Expr>,
    /// The `methods` entries this branch defines, by identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<ConditionalMember>,
    /// The load-time conditionals nested in this branch, which Ruby
    /// evaluates only when the branch runs; written inside it, ordered by
    /// their start among the branch's methods.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<ConditionalDefinitions>,
    /// The classes and modules this branch declares, in source order.
    /// Each is an ordinary library class (with what it nests), so analysis
    /// types it; the Ruby family loads its file inside the branch, so it
    /// exists only when Ruby runs the branch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declarations: Vec<ConditionalDeclaration>,
    /// The writes through the class's own writers this branch makes as it runs
    /// (`self.error_status = :ok`), in source order. Kept only once the branch
    /// Ruby takes is settled, when they join the class body's statements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<Expr>,
}

/// A `class` / `module` statement in a [`ConditionalArm`]: the name it
/// declares, qualified, and where the statement starts, which orders it
/// among the branch's methods.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionalDeclaration {
    pub name: ClassId,
    pub start: u32,
}

impl ConditionalDefinitions {
    /// The names every branch (and every nested conditional) declares.
    pub fn declared_names(&self) -> Vec<&ClassId> {
        let mut out = Vec::new();
        for arm in &self.arms {
            out.extend(arm.declarations.iter().map(|d| &d.name));
            for nested in &arm.nested {
                out.extend(nested.declared_names());
            }
        }
        out
    }
}

/// One method a [`ConditionalArm`] defines: its name, side and the span
/// of its name in the `def` header, which tells it from another branch's
/// definition of the same name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionalMember {
    pub name: Symbol,
    pub receiver: MethodReceiver,
    pub name_span: Span,
}

impl ConditionalMember {
    pub fn of(method: &MethodDef) -> Self {
        Self { name: method.name.clone(), receiver: method.receiver, name_span: method.name_span }
    }

    pub fn is(&self, method: &MethodDef) -> bool {
        self.name == method.name && self.receiver == method.receiver && self.name_span == method.name_span
    }
}

impl ConditionalDefinitions {
    /// Whether a branch of this statement, or of a conditional nested in
    /// one, defines `method`.
    pub fn contains(&self, method: &MethodDef) -> bool {
        self.arms.iter().any(|arm| arm.methods.iter().any(|m| m.is(method)) || arm.nested.iter().any(|n| n.contains(method)))
    }
}

/// One module an `include` took into a class. `include A, B` is two, `B` then
/// `A`, as Ruby takes them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Include {
    pub module: ClassId,
    /// The `include` call; synthetic for one no source wrote.
    #[serde(default, skip_serializing_if = "Span::is_synthetic")]
    pub span: Span,
}

impl Include {
    /// One no source wrote.
    pub fn generated(module: ClassId) -> Self {
        Include { module, span: Span::synthetic() }
    }

    /// What the call at `span` takes, given its arguments as written: Ruby
    /// takes the last first.
    pub fn of_call(modules: Vec<ClassId>, span: Span) -> impl Iterator<Item = Include> {
        modules.into_iter().rev().map(move |module| Include { module, span })
    }

    /// Where the source wrote this `include`; `None` for one a pass added,
    /// which is in no file.
    pub fn source(&self) -> Option<Span> {
        Some(self.span).filter(|span| !span.is_synthetic())
    }
}
