//! Model class-body statements that no pass claims.
//!
//! `ModelBodyItem::Unknown` is a holding pen, not a verdict: broadcasts
//! (`broadcasts_to`), markers (`primary_abstract_class`), block-form
//! callbacks and class-scope constants are all fished out of it by later
//! recognizers. Whatever nobody claims never reaches the lowered output.
//! That used to be an emit-time warning, which `check` never prints: a
//! macro roundhouse does not model (a gem DSL, an app class method called
//! from the body) or an option a known macro declines checked with zero
//! errors while its behaviour was missing from the program (AGENTS.md
//! invariant 6).
//!
//! Every call on the model (implicit, `self`, or its own constant) left here is an
//! error now ([`unclaimed_calls`] lists them), unless it is
//! - claimed: a pass lowers exactly that shape ([`claimed`] names the
//!   pass for each entry and asks it by span where it declines some
//!   forms), or
//! - a known no-op on every target (visibility keywords, sorbet annotations).
//!
//! So is a statement that reaches outside the class (a call on another
//! object, a write through one, a `@@x` or `$x` write: `reaches_outside`)
//! unless ingest marked it to run as a plain class's does.
//!
//! A call that already carries its own diagnostic (an unresolved
//! `include`) or a project extension's attribute macro (refused by
//! `analyze::diagnostics::attribute_macro_refusals`) is not reported a
//! second time.

pub(crate) mod hooks;
mod subclasses;

use crate::analyze::ConstResolver;
use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::Model;
use crate::expr::{Expr, ExprNode, Literal};
use crate::schema::Schema;
use crate::span::Span;

/// The `attribute` types whose writer casts as ActiveModel's: `:boolean` inline on every target, the others in the
/// Ruby family's writers (`emit::ruby::library`); `project::report_attribute_casts` refuses those elsewhere.
pub(crate) const ATTRIBUTE_CASTS: &[&str] = &["boolean", "string", "text", "integer", "float", "decimal", "date", "datetime"];

/// One unclaimed class-body statement.
pub(crate) struct Unclaimed {
    pub span: Span,
    pub name: String,
    /// Why a pass that knows the macro declined this form, when it says.
    pub reason: Option<String>,
}

/// The model's class-body statements no pass claims, in body order.
pub(crate) fn unclaimed_calls(model: &Model, schema: &Schema) -> Vec<Unclaimed> {
    calls(model, schema, None)
}

const IN_A_CONDITION: &str = "it is written in a condition of the class body";

/// A statement that leaves the program as it is, wherever it stands.
fn changes_nothing(expr: &crate::expr::Expr) -> bool {
    let ExprNode::Send { recv, method, args, .. } = &*expr.node else { return false };
    let value = |wanted: &dyn Fn(&Literal) -> bool| matches!(args.as_slice(), [a] if matches!(&*a.node, ExprNode::Lit { value } if wanted(value)));
    match method.as_str() {
        // A bare visibility keyword is a marker for the `def`s after it (the method walk reads it as one).
        "private" | "protected" | "public" => recv.is_none(),
        // It restricts access from outside the class, which a program that runs on Rails never makes.
        "private_constant" => true,
        // Rails' own default (no `config.active_record.strict_loading_by_default`).
        "strict_loading_by_default=" => recv.is_some() && value(&|v| matches!(v, Literal::Bool { value: false })),
        // Rails' own default too.
        "inheritance_column=" => {
            recv.is_some()
                && value(&|v| match v {
                    Literal::Str { value } => value == "type",
                    Literal::Sym { value } => value.as_str() == "type",
                    _ => false,
                })
        }
        // sorbet's pure ANNOTATIONS. The library-class walk drops
        // these at ingest; a model never saw them until an abstract
        // base outside `app/models` started being classified as one,
        // and then every such base reported its `abstract!` as
        // unlowered DSL. They carry types and nothing else, and the
        // emitted tree has no sorbet-runtime to read them.
        "abstract!" | "interface!" | "final!" | "sealed!" | "sig" | "type_parameters" => true,
        // The mixin spelling of the same thing, and `ActiveModel::Callbacks`, which only makes `define_model_callbacks`
        // callable: `markers` lowers or reports that itself.
        "extend" => args.first().is_some_and(|a| {
            let ExprNode::Const { path } = &*a.node else { return false };
            let written = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
            matches!(written.as_str(), "T::Sig" | "T::Helpers" | "T::Generic" | "ActiveModel::Callbacks")
        }),
        _ => false,
    }
}

/// Each declaration written in a branch of an `if` or a `case` that is a statement of the body: no pass reads one there.
fn in_a_condition(statement: &crate::expr::Expr, out: &mut Vec<Unclaimed>) {
    fn branch(e: &crate::expr::Expr, out: &mut Vec<Unclaimed>) {
        use crate::expr::{BODY_STATEMENT, CONCERN_PREPEND, INHERITED_VISIBILITY, REPLAYED_CLASS_BODY};
        let claimed = e.decisions & (BODY_STATEMENT | CONCERN_PREPEND | INHERITED_VISIBILITY | REPLAYED_CLASS_BODY) != 0;
        // Not here: `lower::encrypts` refuses one under a condition itself.
        let refused = matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "encrypts");
        if claimed || refused || changes_nothing(e) || e.diagnostic().is_some() || crate::ingest::database_ownership::claims_model_statement(e) {
            return;
        }
        match &*e.node {
            ExprNode::Seq { exprs } => exprs.iter().for_each(|e| branch(e, out)),
            ExprNode::Send { recv, method, .. }
                if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                    && !matches!(method.as_str(), "raise" | "require" | "require_relative" | "puts" | "warn" | "==" | "!=" | "===") =>
            {
                out.push(Unclaimed {
                    span: e.span,
                    name: method.to_string(),
                    reason: Some(IN_A_CONDITION.to_string()),
                });
            }
            _ => in_a_condition(e, out),
        }
    }
    match &*statement.node {
        ExprNode::If { then_branch, else_branch, .. } => {
            branch(then_branch, out);
            branch(else_branch, out);
        }
        ExprNode::Case { arms, .. } => arms.iter().for_each(|arm| branch(&arm.body, out)),
        _ => {}
    }
}

fn calls(
    model: &Model,
    schema: &Schema,
    context: Option<(&ConstResolver, &crate::extensions::Extensions)>,
) -> Vec<Unclaimed> {
    use crate::diagnostic::{Diagnostic, Severity};
    use crate::expr::LValue;
    let mut out = Vec::new();

    for item in &model.body {
        let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { continue };
        // Run where the source has it (`ingest::app_extension_calls`, `ingest::body_statements`),
        // or a class macro `ingest::class_macros` refused and reports itself.
        if expr.decisions & crate::expr::RUNS_IN_CLASS_BODY != 0 || model.refused_class_macros.contains(&expr.span) {
            continue;
        }
        // A model's statement that reaches outside it runs as a plain class's does (marked at ingest), or
        // is reported: nothing on the model path lowers one. Ahead of the diagnostic skip below, as the analyzer's note
        // on a call it cannot dispatch (`Registry.missing(self)`) is not itself reported.
        // Another model's `primary_key =` stays as it was: `parse_primary_key_decl` reads only a model's own.
        if super::reaches_outside(expr, model) && !matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == "primary_key=") {
            // A declaration in a condition is named by itself.
            let before = out.len();
            in_a_condition(expr, &mut out);
            if out.len() > before {
                continue;
            }
            let name = match &*expr.node {
                ExprNode::Send { method, .. } => method.to_string(),
                _ => "class-body statement".to_string(),
            };
            // As `in_a_condition`'s: a gem's condition mostly picks what this app is not.
            let reason = matches!(&*expr.node, ExprNode::If { .. } | ExprNode::Case { .. }).then(|| IN_A_CONDITION.to_string());
            out.push(Unclaimed { span: expr.span, name, reason });
            continue;
        }
        // An unresolved `include` and the like carry their own diagnostic.
        if expr.diagnostic().is_some() {
            continue;
        }
        // `prepend Concern`: the concern splice carried the module's
        // `prepended do` items here and the Ruby emit writes the line.
        if expr.decisions & crate::expr::CONCERN_PREPEND != 0 {
            continue;
        }
        // `connects_to` / `establish_connection`: the model's database,
        // decided (or refused) by `ingest::database_ownership`.
        if crate::ingest::database_ownership::claims_model_statement(expr) {
            continue;
        }
        // Claimed by `apply_inherited_visibility` and `analyze::private_calls`.
        if expr.decisions & crate::expr::INHERITED_VISIBILITY != 0 {
            continue;
        }
        // Kernel's own call around the class's state runs there too (`loop do @l << 1 … end`).
        if super::touches_class_ivar(expr) && plain_call_without_macros(expr) {
            continue;
        }
        // Class-scope constants — claimed by analyze::extract_const_assignments.
        if matches!(&*expr.node, ExprNode::Assign { target: LValue::Const { .. }, .. }) {
            continue;
        }
        let ExprNode::Send { recv, method, args, .. } = &*expr.node else {
            in_a_condition(expr, &mut out);
            continue;
        };
        let name = method.as_str();
        // The extension pass reports its receiverless declaration itself, even
        // at a synthetic span, where the usual source-location dedup cannot help.
        if recv.is_none() && context.is_some_and(|(_, extensions)| extensions.attribute_macro(name).is_some()) {
            continue;
        }
        // `KINDS.each { |k| define_method(…) }` that `define_method_loop` could not unroll: `check`'s error (`unrolled_loop_diagnostics`).
        if super::defines_methods_in_block(expr) {
            continue;
        }
        if let Some(recv) = recv {
            // Ask the recognizers below about the actual expression. A claim
            // based only on a method name must match its pass's receiver too.
            let on_model = match &*recv.node {
                ExprNode::SelfRef => true,
                ExprNode::Const { path } => {
                    context.and_then(|(r, _)| r.namespace(recv.span, path)) == Some(&model.name)
                }
                _ => false,
            };
            if !on_model {
                continue;
            }
            if matches!(name, "==" | "!=" | "<=" | ">=" | "===") {
                continue;
            }
            // `inheritance_column = nil` / `false` turns STI off, which
            // `lower::sti_scope` models. A column name stays unsupported.
            if crate::lower::sti_scope::turns_sti_off(expr).is_some() {
                continue;
            }
            // Literal table settings are consumed by ingest::model's
            // explicit_class_setting; dynamic values remain unsupported.
            if matches!(&*recv.node, ExprNode::SelfRef)
                && matches!(name, "table_name=" | "table_name_prefix=")
                && args.len() == 1
                && matches!(&*args[0].node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } })
            {
                continue;
            }
        }
        if changes_nothing(expr) {
            continue;
        }
        // `attr_accessor`/`attr_reader`/`attr_writer` — claimed by
        // markers::push_attribute_api_methods, which synthesizes the
        // virtual attributes the permit filter counts as writers.
        if recv.is_none() && matches!(name, "attr_accessor" | "attr_reader" | "attr_writer") {
            continue;
        }
        // `has_one_attached` / `has_many_attached :name` (with or
        // without a variants block) — claimed by lower::attached on
        // exactly that shape. Campfire's three (`avatar`, `attachment`,
        // `logo`) were reported as not lowered on every emit while the
        // attachment lowering ran on each.
        if (name == "has_one_attached" || name == "has_many_attached") && crate::lower::attached::claims(expr) {
            continue;
        }
        // `broadcasts_to` — claimed by lower::broadcasts.
        if recv.is_none() && name == "broadcasts_to" && crate::lower::broadcasts::broadcasts_to(model, args).is_ok() {
            continue;
        }
        // `typed_store` — claimed by lower::typed_store's shared
        // method synthesis (all targets).
        if recv.is_none() && name == "typed_store" {
            continue;
        }
        // `has_secure_password` — claimed by lower::secure_password's
        // shared method synthesis (all targets).
        if recv.is_none() && name == "has_secure_password" {
            continue;
        }
        // `has_secure_token` — claimed by lower::secure_token, which
        // expands the bare/`length:`/`on:` forms it can honor. Asked
        // by span rather than re-derived, same as has_json/
        // has_rich_text below: an option it declines to expand keeps
        // warning.
        if name == "has_secure_token"
            && crate::lower::secure_token::secure_token_decls(&model.body)
                .iter()
                .any(|d| d.span == expr.span)
        {
            continue;
        }
        // `extend FriendlyId` / `friendly_id :col, use: [...]` — claimed
        // by lower::friendly_id on the configurations it honors. The
        // slug-generation gap that remains is reported once, below the
        // claim, as its own warning.
        if (name == "friendly_id" || name == "extend")
            && crate::lower::friendly_id::claims(model, expr.span)
        {
            if name == "friendly_id" {
                if let Some((span, message)) = crate::lower::friendly_id::write_gap(model) {
                    let kind = crate::diagnostic::DiagnosticKind::LowerResidue {
                        pass: crate::ident::Symbol::from("friendly_id"),
                        construct: crate::ident::Symbol::from("friendly_id"),
                        reason: crate::ident::Symbol::from("slug generation on save"),
                    };
                    crate::emit::diagnostics::push(Diagnostic {
                        span,
                        severity: Severity::Warning,
                        kind,
                        message,
                    });
                }
            }
            continue;
        }
        // `generates_token_for :purpose, expires_in: D do … end` —
        // claimed by lower::generates_token_for for the forms it
        // expands; asked by span for the same reason.
        if name == "generates_token_for" && crate::lower::generates_token_for::claims(model, expr.span) {
            continue;
        }
        // `has_json :col, key: <literal>, …` — claimed by
        // lower::has_json's shared method synthesis. A declaration
        // carrying a schema entry that pass cannot expand (a
        // symbol-declared type, whose Rails default is nil) is NOT
        // claimed and keeps warning: half an expansion is worse than
        // none. `has_json_decls` is the one place that decides which
        // declarations are claimed; this test asks it rather than
        // re-deriving the shape (same dance as `has_rich_text`).
        if name == "has_json"
            && crate::lower::has_json::has_json_decls(&model.body)
                .iter()
                .any(|d| d.span == expr.span)
        {
            continue;
        }
        // `store_accessor :col, :key` over a JSON column — expanded into the model's own reader and writer per key
        // by `ingest::store_accessor`, which answers for the declarations it expanded.
        if name == "store_accessor" && crate::ingest::store_accessor::claims(model, schema, expr) {
            continue;
        }
        // `alias_attribute :new, :column` — the alias's reader, writer and predicate written into the model by
        // `ingest::alias_attribute`, which answers for the declarations it expanded.
        if name == "alias_attribute" && crate::ingest::alias_attribute::claims(model, schema, expr) {
            continue;
        }
        // `serialize :col, coder: JSON` (and legacy positional `JSON`) —
        // claimed by lower::serialize; accessors go through RoundhouseJsonColumn.
        if matches!(name, "serialize" | "store")
            && crate::lower::serialize::serialize_decls(model)
                .iter()
                .any(|d| d.span == expr.span)
        {
            continue;
        }
        // `serialize :col, coder: Coder` — claimed by lower::serialize too, through the coder's load/dump.
        if name == "serialize" && crate::lower::serialize::coded_serialize_decls(model).iter().any(|d| d.span == expr.span) {
            continue;
        }
        // `encrypts :col, ...` — claimed by lower::encrypts; accessors go through ActiveRecord::Encryption.
        if name == "encrypts" && crate::lower::encrypts::claims(model, expr.span) {
            continue;
        }
        // `default_scope { where(…) }`, static or read at build time —
        // claimed by lower::default_scope (the runtime Relation applies
        // it; a target without one reports it per target). Other shapes
        // keep warning.
        if name == "default_scope" && crate::lower::default_scope::claims(model, expr) {
            continue;
        }
        // Bare `has_rich_text :body` — claimed by lower::rich_text.
        // The option-carrying forms (`encrypted:`, `store_if_blank:`)
        // are NOT claimed: each changes the expansion and none is
        // implemented, so they keep warning. `rich_text_attrs` is the
        // one place that decides which shape is claimed; this test
        // asks it rather than re-deriving the arity.
        if name == "has_rich_text"
            && crate::lower::rich_text::rich_text_attrs(model)
                .iter()
                .any(|(span, _)| *span == expr.span)
        {
            continue;
        }
        // Bare `has_markdown :body` — claimed by lower::plain_text_attr
        // (named plain-text association+storage) only when the
        // `action_text_markdowns` table is present. Option-carrying
        // forms and missing-table apps stay unclaimed.
        if name == "has_markdown"
            && crate::lower::plain_text_attr::record_table_present(schema)
            && crate::lower::plain_text_attr::plain_text_attrs(model)
                .iter()
                .any(|(span, _)| *span == expr.span)
        {
            continue;
        }
        // `normalizes :attr, with: ->(v) { … }` over columns — claimed by
        // `lower::normalizes` (the `_normalize_<attr>` class method the
        // column writer and finders call). Another `with:`, or an
        // attribute that isn't a column, stays unclaimed and warns.
        if name == "normalizes"
            && crate::lower::normalizes::lowers_call(model, expr, |attr| {
                schema.tables.get(&model.table.0).is_some_and(|t| t.columns.iter().any(|c| c.name == *attr))
            })
        {
            continue;
        }
        // `attribute :name` — claimed by
        // markers::push_attribute_api_methods (virtual attributes),
        // with an optional type and a supported `default:`. A
        // default over an existing column of the column's type has left
        // the body for `Model::attribute_defaults`
        // (`ingest::column_attribute_defaults`); one of another type, one
        // this lowering does not read, or one beside the model's own writer
        // (`markers::default_beside_source_writer`) stays unclaimed and
        // warns, as other arities do.
        if recv.is_none() && name == "attribute" {
            if let ExprNode::Send { args, .. } = &*expr.node {
                if let Some((_, attr, _)) = crate::lower::serialize::json_attribute_decls(model)
                    .into_iter()
                    .find(|(span, _, _)| *span == expr.span)
                    && let Some(col) = schema.tables.get(&model.table.0).and_then(|t| t.columns.iter().find(|c| c.name == attr))
                    && crate::lower::column_slot::ColumnSlot::classify(col, model).is_json()
                {
                    continue;
                }
                if let Some((attr, _)) = crate::lower::column_slot::EncryptedCast::parse_encrypted_attribute_args(args)
                    && let Some(col) = schema.tables.get(&model.table.0).and_then(|t| t.columns.iter().find(|c| c.name == attr))
                    && crate::lower::column_slot::ColumnSlot::classify(col, model).has_encrypted_cast()
                {
                    if has_default(args) {
                        out.push(Unclaimed {
                            span: expr.span,
                            name: name.to_string(),
                            reason: Some(format!("the `default:` of `{attr}`, an encrypted {} column, is not applied to a new record", super::column_type_word(&col.col_type))),
                        });
                    }
                    continue;
                }
                if let Some(decl) = super::markers::attribute_api_decl(args)
                    && !(super::markers::has_app_options(decl.options)
                        && schema.tables.get(&model.table.0).is_some_and(|t| t.columns.iter().any(|c| c.name == *decl.name)))
                    && !super::markers::default_beside_source_writer(&model.body, args)
                {
                    let attr = decl.name;
                    let column = schema.tables.get(&model.table.0).and_then(|t| t.columns.iter().find(|c| c.name == *attr));
                    match (decl.ty, column) {
                        // Over a column of another type, the column's cast, reader and storage are kept
                        // (`markers::attribute_matches_column`).
                        (Some(ty), Some(col))
                            if !model.enums.contains_key(attr)
                                && !super::markers::attribute_matches_column(ty.as_str(), col)
                                && !crate::lower::column_slot::ColumnSlot::classify(col, model).has_encrypted_cast() =>
                        {
                            out.push(Unclaimed {
                                span: expr.span,
                                name: name.to_string(),
                                reason: Some(format!(
                                    "`attribute :{attr}, :{ty}` over a {}{} column: the column's type is kept (its reader and storage don't follow the declared type)",
                                    super::column_type_word(&col.col_type),
                                    if col.array { " array" } else { "" },
                                )),
                            });
                            continue;
                        }
                        // A type the synthesized writer does not cast (an app's registered type) would assign verbatim.
                        (Some(ty), None) if !ATTRIBUTE_CASTS.contains(&ty.as_str()) => {
                            out.push(Unclaimed {
                                span: expr.span,
                                name: name.to_string(),
                                reason: Some(format!("no writer casts `:{ty}`, so the value would be kept as assigned")),
                            });
                            continue;
                        }
                        _ => continue,
                    }
                }
            }
        }
        // `primary_abstract_class` — claimed by markers.rs. The `self.` and
        // own-class spellings keep the treatment they had before receivers
        // were checked here.
        if name == "primary_abstract_class" {
            continue;
        }
        // `self.abstract_class = true|false` — the older spelling of the
        // same marker, read in order by `markers::is_abstract_class`.
        if name == "abstract_class=" && super::markers::is_literal_abstract_class_write(expr) {
            continue;
        }
        if super::adapter_emit::locking::is_setting(expr) {
            continue;
        }
        // What of it is not carried, `composite_key::diagnostics` says.
        if name == "primary_key=" && crate::lower::composite_key::declared(model).is_some() {
            continue;
        }
        // `include Notifications` — a model concern, spliced by the
        // analyzer (`model_includes` + `concern_model_items`) into the
        // includer's registry and lowered with its methods; nothing is
        // left for an emitter to lower. Framework marker includes are
        // dropped by `model_includes` for the same reason.
        if recv.is_none() && name == "include" {
            continue;
        }
        // Block-form and lambda-argument lifecycle hooks
        // (`before_create -> { … }`) — both claimed by
        // markers::push_block_callback, on the shape it reads: a block,
        // or a parameterless lambda as the first argument.
        // Exactly the shapes `markers::push_block_callback` lowers
        // (`block_callback_shape`); a declined one reports below.
        if super::markers::block_callback_shape(expr).is_some() {
            continue;
        }
        // Reported once by the shared analysis diagnostic, on every target.
        if recv.is_none() && name == "encrypts" {
            continue;
        }
        let reason = match name {
            "friendly_id" => crate::lower::friendly_id::decline_reason(model),
            "broadcasts_to" if recv.is_none() => crate::lower::broadcasts::broadcasts_to(model, args).err(),
            _ => None,
        };
        out.push(Unclaimed { span: expr.span, name: name.to_string(), reason });
    }
    out
}

/// A receiverless or `self.` call in `PLAIN_CALLS` whose block and arguments
/// make no call that could be a macro of the class.
fn plain_call_without_macros(statement: &crate::expr::Expr) -> bool {
    use crate::expr::Expr;
    fn on_class(e: &Expr) -> Option<&str> {
        match &*e.node {
            ExprNode::Send { recv, method, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => {
                Some(method.as_str())
            }
            _ => None,
        }
    }
    fn macro_inside(e: &Expr) -> bool {
        let mut found = false;
        e.node.for_each_child(&mut |child| {
            found = found || on_class(child).is_some_and(|m| !super::PLAIN_CALLS.contains(&m)) || macro_inside(child);
        });
        found
    }
    on_class(statement).is_some_and(|m| super::PLAIN_CALLS.contains(&m)) && !macro_inside(statement)
}

/// One error per unclaimed statement of every model.
pub(crate) fn diagnostics(app: &App) -> Vec<Diagnostic> {
    use crate::diagnostic::Severity;
    let mut out = Vec::new();
    let resolver = app.const_resolver.for_sources(&app.sources);
    for model in &app.models {
        let mut unclaimed = calls(model, &app.schema, Some((&resolver, &app.extensions)));
        // The ruby family runs these as methods; every other target refuses them itself (each module's `refuse`).
        unclaimed.retain(|call| {
            !model.body.iter().any(|item| matches!(item, crate::dialect::ModelBodyItem::Unknown { expr, .. }
                if expr.span == call.span
                    && (crate::ingest::validate_block::expands(app, model, expr)
                        || crate::ingest::validates_with::expands(app, model, expr)
                        || crate::ingest::each_validator::expands(app, model, expr)
                        || crate::ingest::nested_attributes::expands(app, model, expr))))
        });
        // The same for a type declared over a column (`project::report_attribute_column_types`).
        if unclaimed.iter().any(|call| call.name == "attribute") {
            let replaced = crate::lower::attribute_column_types::replacements(app);
            unclaimed.retain(|call| {
                call.name != "attribute"
                    || !model.body.iter().any(|item| matches!(item, crate::dialect::ModelBodyItem::Unknown { expr, .. }
                        if expr.span == call.span && crate::lower::attribute_column_types::carries(app, &replaced, model, expr)))
            });
        }
        // Not an error in a gem: its conditions mostly pick what this app is not (Mongoid's scopes, a controller's helpers).
        let (in_a_gem, refused): (Vec<_>, Vec<_>) = unclaimed.into_iter().partition(|call| {
            call.reason.as_deref() == Some(IN_A_CONDITION)
                && app.source_path(call.span.file).is_some_and(crate::ingest::absence_guards::is_source_gem_path)
        });
        out.extend(diagnostics_for_calls(model, refused));
        out.extend(diagnostics_for_calls(model, in_a_gem).into_iter().map(|d| Diagnostic { severity: Severity::Warning, ..d }));
    }
    out.extend(app.models.iter().filter_map(|model| own_initialize(app, model)));
    out.extend(subclasses::diagnostics(app));
    out.extend(crate::lower::composite_key::diagnostics(app));
    out.extend(crate::lower::composite_key::id_reads(app));
    // The caller keeps the earlier, more specific error at a declaration's span.
    out.extend(hooks::diagnostics(app, None));
    out
}

/// A table-backed model's `initialize`: the one written from its columns takes its place, and nothing would say so.
fn own_initialize(app: &App, model: &Model) -> Option<Diagnostic> {
    if !app.schema.tables.contains_key(&model.table.0) {
        return None;
    }
    let method = model.methods().find(|m| m.name.as_str() == "initialize" && m.receiver == crate::dialect::MethodReceiver::Instance)?;
    // Not one that only hands its arguments on: the columns' own does the same.
    if matches!(&*method.body.node, ExprNode::Super { args: None, .. }) {
        return None;
    }
    // Not the name alone where there is one: a method the app wrote is found by the span of its body.
    let span = if method.name_span.is_synthetic() { method.body.span } else { method.name_span };
    let detail = format!(
        "`initialize` of `{}` is not modelled: a record is built from its columns, so what this method does would be dropped from the output",
        model.name.0.as_str()
    );
    Some(Diagnostic::unsupported(span, None, "initialize", detail))
}

/// One error per unclaimed statement of `model`.
pub fn model_diagnostics(model: &Model, schema: &Schema) -> Vec<Diagnostic> {
    diagnostics_for_calls(model, unclaimed_calls(model, schema))
}

fn diagnostics_for_calls(model: &Model, calls: Vec<Unclaimed>) -> Vec<Diagnostic> {
    calls.into_iter()
        .map(|call| {
            let mut detail = format!(
                "`{}` in the body of `{}` is not modelled, so its effect would be dropped from the output",
                call.name,
                model.name.0.as_str()
            );
            if let Some(reason) = &call.reason {
                detail.push_str(": ");
                detail.push_str(reason);
            }
            Diagnostic::unsupported(call.span, None, call.name.as_str(), detail)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::ModelBodyItem;
    use crate::expr::Expr;
    use crate::ident::Symbol;

    fn send(method: &str, args: Vec<Expr>) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: None, method: Symbol::from(method), args, block: None, parenthesized: false },
        )
    }

    fn sym(value: &str) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: Symbol::from(value) } })
    }

    fn model(body: Vec<Expr>) -> Model {
        Model {
            dependent_guards: Default::default(),
            name: crate::ident::ClassId(Symbol::from("Article")),
            parent: None,
            parent_span: Default::default(),
            table: crate::ident::TableRef(Symbol::from("articles")),
            primary_key: None,
            attributes: Default::default(),
            body: body
                .into_iter()
                .map(|expr| ModelBodyItem::Unknown { expr, leading_comments: vec![], leading_blank_line: false })
                .collect(),
            enums: Default::default(),
            enum_defaults: Default::default(),
            enum_validated: Default::default(),
            mounted_uploaders: Default::default(),
            attribute_defaults: Default::default(),
            subclass_late_defaults: Default::default(),
            class_attr_defaults: Default::default(),
            lexical_shadows: Vec::new(),
            shares_attributes_with_clones: false,
            imported_by_gem: false,
            commit_callbacks_reversed: false,
            runs_after_initialize: false,
            suppressed_broadcasts: Vec::new(),
            singleton_coders: Vec::new(),
            sti_subclass_names: Vec::new(),
            i18n: Default::default(),
            span: Span::synthetic(),
            mixin_sends: Default::default(),
            select_aliases: Default::default(),
            refused_class_macros: Vec::new(),
            declined_encrypts: Vec::new(),
        }
    }

    fn names(model: &Model) -> Vec<String> {
        unclaimed_calls(model, &Schema::default()).into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn an_unknown_macro_is_unclaimed() {
        assert_eq!(names(&model(vec![send("positioned_by", vec![sym("position")])])), ["positioned_by"]);
    }

    #[test]
    fn no_op_calls_and_sorbet_extends_are_not_reported() {
        let t_sig = Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("T"), Symbol::from("Sig")] },
        );
        let m = model(vec![send("private", vec![]), send("private_constant", vec![sym("X")]), send("extend", vec![t_sig])]);
        assert!(names(&m).is_empty());
    }

    #[test]
    fn an_attachment_option_that_is_not_lowered_is_unclaimed() {
        let hash = |key: &str, value: &str| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Hash { entries: vec![(sym(key), sym(value))], kwargs: true },
            )
        };
        let claimed = model(vec![send("has_one_attached", vec![sym("avatar"), hash("dependent", "purge")])]);
        assert!(names(&claimed).is_empty());
        // A `service:`, and a `dependent:` policy the destroy hook does not write.
        for (key, value) in [("service", "mirror"), ("dependent", "destroy")] {
            let declined = model(vec![send("has_one_attached", vec![sym("cover"), hash(key, value)])]);
            assert_eq!(names(&declined), ["has_one_attached"], "{key}: {value}");
        }
    }

    #[test]
    fn a_call_with_its_own_diagnostic_is_not_reported_again() {
        let mut include = send("positioned_by", vec![]);
        include.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
            target: None,
            construct: Symbol::from("positioned_by"),
            detail: String::new(),
        }));
        assert!(names(&model(vec![include])).is_empty());
    }

    #[test]
    fn a_class_macro_the_evaluator_refused_is_reported_by_it_alone() {
        let mut call = send("setting", vec![sym("name")]);
        call.span = Span { file: crate::span::FileId(1), start: 4, end: 17 };
        let mut refusing = model(vec![call, send("shout", vec![sym("title")])]);
        refusing.refused_class_macros.push(Span { file: crate::span::FileId(1), start: 4, end: 17 });
        assert!(names(&refusing) == ["shout"]);
    }
}

/// Whether an `attribute` call gives a `default:` other than nil.
fn has_default(args: &[Expr]) -> bool {
    args.iter().any(|arg| {
        matches!(&*arg.node, ExprNode::Hash { entries, .. } if entries.iter().any(|(key, value)| {
            matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value: key } } if key.as_str() == "default")
                && !matches!(&*value.node, ExprNode::Lit { value: Literal::Nil })
        }))
    })
}
