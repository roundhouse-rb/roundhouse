//! Validations: lower `validates :attr, presence: true, length: { ... }` into
//! a single `def validate` body. Each rule expands to inline IR (`if cond
//! then errors << "msg" end`) rather than a helper-call into the runtime
//! Validations module — the Phase 2.5(a) lowerer per docs/archive/rust-migration-plan.md.
//!
//! Inline expansion wins three ways: (1) error messages are string-literal
//! constants, no runtime interpolation, (2) typed targets (Rust, Crystal,
//! strict TS) avoid the `untyped value` channel that the Validations module
//! forces, (3) every target gets the same expansion — no per-target adapter
//! for the Validations module's dispatch shape.
//!
//! One top-level `def validate` per model; rules across multiple attrs each
//! append their own stmt block to the body.

use crate::dialect::{AccessorKind, Association, MethodDef, MethodReceiver, Model, ValidationRule};
use crate::effect::EffectSet;
use crate::expr::{ArrayStyle, BoolOpKind, BoolOpSurface, Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ingest::alias_attribute::query_column;
use crate::span::Span;
use crate::ty::Ty;

use super::{class_const, fn_sig, seq, ErrorsReaders};

pub(super) fn push_validate_method(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    models: &[Model],
    errors_readers: ErrorsReaders,
    runtime_relation: super::RuntimeRelation,
    primary_key: &Symbol,
    table: Option<&crate::schema::Table>,
    schema: &crate::schema::Schema,
) {
    let model_msgs = Messages(Some(model), None, None, None, None);
    let mut stmts: Vec<Expr> = Vec::new();
    // The strict targets' uniqueness probes (`adapter_emit::uniqueness`),
    // added beside `validate`, which calls them.
    let mut probes: Vec<MethodDef> = Vec::new();
    let mut uniqueness_cond_idx: usize = 0;
    let imported = model.imported_by_gem && runtime_relation == super::RuntimeRelation::Present;
    let store_attrs: crate::det::HashSet<Symbol> = crate::lower::typed_store::typed_store_decls(&model.body)
        .into_iter()
        .flat_map(|(_, attrs)| attrs.into_iter().map(|a| a.name))
        .collect();
    let defaulted_attrs: crate::det::HashSet<Symbol> =
        super::markers::attribute_api_defaults(&model.body).into_iter().map(|(name, _)| name).collect();
    let encrypted_attrs: crate::det::HashSet<Symbol> = crate::lower::encrypts::encrypted_columns(model);
    let serialized_attrs: crate::det::HashSet<Symbol> = crate::lower::serialize::serialize_decls(model)
        .into_iter()
        .map(|d| d.column)
        .chain(
            table
                .iter()
                .flat_map(|t| t.columns.iter())
                .filter(|c| matches!(c.col_type, crate::schema::ColumnType::Json | crate::schema::ColumnType::Jsonb | crate::schema::ColumnType::Hstore))
                .map(|c| c.name.clone()),
        )
        .collect();
    let temporal_attrs: crate::det::HashSet<Symbol> = table
        .iter()
        .flat_map(|t| t.columns.iter())
        .filter(|c| {
            matches!(
                c.col_type,
                crate::schema::ColumnType::Date | crate::schema::ColumnType::DateTime | crate::schema::ColumnType::Time | crate::schema::ColumnType::Clock
            )
        })
        .map(|c| c.name.clone())
        .collect();

    let has_persisted = !super::markers::is_active_model_only(model);

    // Unprepended validations and belongs_to checks keep declaration order.
    let mut passwords_checked: Vec<Symbol> = Vec::new();
    for item in model.validation_order() {
        let span = item.span();
        match item {
            crate::dialect::ModelBodyItem::Validation { validation: v, .. } => {
                // The validation's own `message:` replaces every error's default.
                let msgs = Messages(Some(model), v.message.as_deref(), v.message_key.as_ref().map(|s| s.as_str()), v.message_proc.as_ref(), v.strict.as_deref());
                // Column type from the model's attributes row (when present).
                // Lets the per-rule generator skip dead `is_a?(Array)` branches
                // for fields the schema declares as `Str` — tsc narrows
                // `Array.isArray(stringField)` to `never` and rejects the
                // subsequent `.length` access.
                // Not the column's type where the model writes its own reader over it: that reader answers what Rails validates, of any type.
                let own_reader = model.methods().any(|d| d.receiver == MethodReceiver::Instance && d.name == v.attribute);
                let attr_ty = model.attributes.fields.get(&v.attribute).filter(|_| !own_reader);
                // `validates :user, presence: true` on a `belongs_to :user` (or
                // `has_one`) names the ASSOCIATION, and Rails asks its reader —
                // `user.blank?`, nil for a record. There is no `@user` slot: the
                // writer sets `@user_id` and caches the record, so the column
                // check below read an ivar nothing writes and rejected every
                // record. The 2023 lobsters snapshot's ReadRibbon validates this
                // way, and its story page (reached once `around_action` ran)
                // could never save a ribbon.
                let is_assoc = model.associations().any(|a| {
                    matches!(a, Association::BelongsTo { name, .. } | Association::HasOne { name, .. }
                        if name == &v.attribute)
                });
                // `validates :image, presence: true` on a `has_one_attached
                // :image` (or `has_many_attached :images`) names the
                // ATTACHMENT. There is no `@image` slot either — the reader
                // builds an `ActiveStorage::Attached` proxy — so the column
                // check rejected every record, attached or not. Rails asks
                // the proxy `blank?`: nothing attached, staged or saved.
                let attachment = attachment_kind(model, &v.attribute);
                // A `has_many` the same: Rails asks the collection `blank?` (lobsters' ModMail `validates :recipients`), whose reader holds what the writer assigned.
                let is_collection = model.associations().any(|a| {
                    matches!(a, Association::HasMany { name, .. } if name == &v.attribute)
                });
                // Not the `@attr` slot a column has: a typed_store attribute lives in its store column, behind the reader Rails validates through.
                // A defaulted `attribute` holds nil in `@attr` until its reader applies the default.
                // Nor for an attribute no column holds (Devise's `password`): Rails validates what its reader answers.
                let virtual_attr = attr_ty.is_none() && !is_assoc && attachment.is_none() && !is_collection && !own_ivar_accessor(model, &v.attribute);
                // Nor where the model writes its own reader over the column's or the accessor's: Rails validates what that answers.
                // On runtime-relation targets, JSON/serialized columns store raw JSON text (`"[]"`) in `@<col>`,
                // so presence/absence/length validations must read the decoded value through the reader.
                let decoded_serialized = runtime_relation == super::RuntimeRelation::Present
                    && serialized_attrs.contains(&v.attribute);
                let through_reader = store_attrs.contains(&v.attribute)
                    || defaulted_attrs.contains(&v.attribute)
                    || encrypted_attrs.contains(&v.attribute)
                    || decoded_serialized
                    || virtual_attr
                    || own_reader;
                for rule in &v.rules {
                    // The enum's own `validate: true` check lists the stored values, which is what the slot holds. A reader the
                    // model writes answers the label, as Rails' enum reader does, and Rails validates through it.
                    let labels;
                    let rule = match (rule, model.enums.get(&v.attribute)) {
                        (ValidationRule::Inclusion { range: None, .. }, Some(mapping))
                            if own_reader && span.is_synthetic() && model.enum_validated.contains(&v.attribute) =>
                        {
                            labels = ValidationRule::Inclusion {
                                values: mapping.iter().map(|(label, _)| Literal::Str { value: label.clone() }).collect(),
                                range: None,
                            };
                            &labels
                        }
                        // A list the model wrote names labels, which Rails' reader answers; the slot holds what they store.
                        (ValidationRule::Inclusion { values, range: None }, Some(mapping))
                            if !through_reader && !(span.is_synthetic() && model.enum_validated.contains(&v.attribute)) =>
                        {
                            labels = ValidationRule::Inclusion { values: stored_for_labels(values, mapping), range: None };
                            &labels
                        }
                        (ValidationRule::Exclusion { values, range: None }, Some(mapping)) if !through_reader => {
                            labels = ValidationRule::Exclusion { values: stored_for_labels(values, mapping), range: None };
                            &labels
                        }
                        _ => rule,
                    };
                    let mut produced = if is_assoc && matches!(rule, ValidationRule::Presence) {
                        let reader = Expr::new(
                            Span::synthetic(),
                            ExprNode::Send {
                                recv: None,
                                method: v.attribute.clone(),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            },
                        );
                        let check = if_with_nil_else(
                            send(reader, "nil?", vec![]),
                            errors_push(v.attribute.as_str(), msgs.error(v.attribute.as_str(), "blank", &Default::default())),
                        );
                        let key = model.associations().find_map(|a| match a {
                            Association::BelongsTo { name, foreign_key, .. } if name == &v.attribute => Some(foreign_key),
                            _ => None,
                        });
                        vec![match key.filter(|_| imported) {
                            Some(key) => while_importing(
                                "_import_validating?",
                                if_with_nil_else(unset_key(key, table), errors_push(key.as_str(), msgs.error(key.as_str(), "blank", &Default::default()))),
                                check,
                            ),
                            None => check,
                        }]
                    } else if is_assoc && matches!(rule, ValidationRule::Absence) {
                        let reader = Expr::new(
                            Span::synthetic(),
                            ExprNode::Send {
                                recv: None,
                                method: v.attribute.clone(),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            },
                        );
                        vec![if_with_nil_else(
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::Send {
                                    recv: Some(send(reader, "nil?", vec![])),
                                    method: Symbol::from("!"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                },
                            ),
                            errors_push(v.attribute.as_str(), msgs.error(v.attribute.as_str(), "present", &Default::default())),
                        )]
                    } else if is_collection && matches!(rule, ValidationRule::Presence) {
                        let reader = Expr::new(
                            Span::synthetic(),
                            ExprNode::Send {
                                recv: None,
                                method: v.attribute.clone(),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            },
                        );
                        vec![if_with_nil_else(
                            send(reader, "empty?", vec![]),
                            errors_push(v.attribute.as_str(), msgs.error(v.attribute.as_str(), "blank", &Default::default())),
                        )]
                    } else if is_collection && matches!(rule, ValidationRule::Absence) {
                        let reader = Expr::new(
                            Span::synthetic(),
                            ExprNode::Send {
                                recv: None,
                                method: v.attribute.clone(),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            },
                        );
                        vec![if_with_nil_else(
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::Send {
                                    recv: Some(send(reader, "empty?", vec![])),
                                    method: Symbol::from("!"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                },
                            ),
                            errors_push(v.attribute.as_str(), msgs.error(v.attribute.as_str(), "present", &Default::default())),
                        )]
                    } else if let (Some(kind), ValidationRule::Presence) = (attachment, rule) {
                        vec![if_with_nil_else(
                            attachment_blank_cond(model, &v.attribute, kind),
                            errors_push(v.attribute.as_str(), msgs.error(v.attribute.as_str(), "blank", &Default::default())),
                        )]
                    } else if matches!(rule, ValidationRule::Presence | ValidationRule::Absence) && crate::ingest::paperclip::reads(model, &v.attribute) {
                        // Paperclip's reader answers an object with a file or without: Rails asks it `blank?`.
                        let (asks, kind) = if matches!(rule, ValidationRule::Presence) { ("blank?", "blank") } else { ("present?", "present") };
                        vec![if_with_nil_else(
                            send(self_call(v.attribute.clone()), asks, vec![]),
                            errors_push(v.attribute.as_str(), msgs.error(v.attribute.as_str(), kind, &Default::default())),
                        )]
                    } else if matches!(rule, ValidationRule::Presence)
                        && model.mounted_uploaders.contains(&v.attribute)
                    {
                        // The uploader, which the reader always answers: Rails asks it `blank?`, no file held.
                        let reader = Expr::new(
                            Span::synthetic(),
                            ExprNode::Send { recv: None, method: v.attribute.clone(), args: vec![], block: None, parenthesized: false },
                        );
                        vec![if_with_nil_else(
                            send(reader, "blank?", vec![]),
                            errors_push(v.attribute.as_str(), msgs.error(v.attribute.as_str(), "blank", &Default::default())),
                        )]
                    } else if matches!(rule, ValidationRule::Acceptance { .. })
                        && super::markers::synthesized_boolean_attribute(model, &v.attribute)
                    {
                        match runtime_relation {
                            // The ruby family's writer stores Rails' cast
                            // (`true`, `false` or nil), which the check
                            // compares as written.
                            super::RuntimeRelation::Present => {
                                validation_rule_to_calls(msgs, &v.attribute, rule, None, runtime_relation)
                            }
                            // A strict target's field turns nil and `""`
                            // into `false`, which the check would reject
                            // where Rails skips it. Reported per target by
                            // `lower::validations::acceptance_gaps_for_target`.
                            super::RuntimeRelation::Absent => Vec::new(),
                        }
                    } else if let ValidationRule::Uniqueness { scope, case_sensitive, allow_nil, allow_blank, conditions } = rule {
                        match runtime_relation {
                            super::RuntimeRelation::Present => {
                                if conditions.is_some() {
                                    uniqueness_cond_idx += 1;
                                }
                                let check = inline_uniqueness_check(
                                    msgs, model, table, primary_key, &v.attribute, scope, *case_sensitive, *allow_nil, *allow_blank, conditions.as_ref(), uniqueness_cond_idx,
                                );
                                vec![if imported { while_importing("_import_skips_uniqueness?", nil(), check) } else { check }]
                            }
                            super::RuntimeRelation::Absent => {
                                match if conditions.is_some() {
                                    None
                                } else {
                                    table.and_then(|table| {
                                        crate::lower::validations::strict_uniqueness_columns(model, table, &v.attribute, scope)
                                            .map(|columns| (table, columns))
                                    })
                                } {
                                    Some((table, (column, scoped))) => {
                                        let name = super::adapter_emit::uniqueness::probe_name(&v.attribute, probes.len());
                                        probes.push(super::adapter_emit::uniqueness::synth_uniqueness_probe(
                                            &model.name, table, schema, name.clone(), &column, &scoped, primary_key, *case_sensitive,
                                        ));
                                        let nilable = super::adapter_emit::uniqueness::nilable(table, &column);
                                        let slot_ty = super::adapter_emit::uniqueness::slot_ty(table, &column);
                                        vec![strict_uniqueness_check(
                                            msgs, &v.attribute, &column, name, nilable, slot_ty.as_ref(), *allow_nil, *allow_blank,
                                        )]
                                    }
                                    // Reported per target by
                                    // `relation_residue::uniqueness_gaps_for_target`.
                                    None => Vec::new(),
                                }
                            }
                        }
                    } else {
                        let rule_attr_ty = if decoded_serialized && matches!(rule, ValidationRule::Confirmation { .. }) {
                            None
                        } else {
                            attr_ty
                        };
                        validation_rule_to_calls(msgs, &v.attribute, rule, rule_attr_ty, runtime_relation)
                    };
                    // A set read when the rule runs names an enum's labels, which only the reader answers: the slot holds what they store.
                    let asks_labels = matches!(rule, ValidationRule::InclusionCall { .. } | ValidationRule::ExclusionCall { .. })
                        && model.enums.contains_key(&v.attribute);
                    if virtual_attr && runtime_relation == super::RuntimeRelation::Present && matches!(rule, ValidationRule::Numericality { .. }) {
                        produced.iter_mut().for_each(|check| read_parsed_number(check, &v.attribute));
                    }
                    if through_reader || asks_labels {
                        for check in &mut produced {
                            read_through_reader(check, &v.attribute);
                        }
                    }
                    if let ValidationRule::Uniqueness { scope, .. } = rule {
                        if runtime_relation == super::RuntimeRelation::Present {
                            // Temporal columns (Date/DateTime/Time) store text in `@<col>_raw`,
                            // not `@<col>`, so uniqueness checks must read through the column reader.
                            let val_col = query_column(model, v.attribute.as_str());
                            if temporal_attrs.contains(&v.attribute) {
                                for check in &mut produced {
                                    read_through_reader(check, &v.attribute);
                                }
                            }
                            if val_col != v.attribute && temporal_attrs.contains(&val_col) {
                                for check in &mut produced {
                                    read_through_reader(check, &val_col);
                                }
                            }
                        }
                        for scope_attr in scope {
                            let scope_col = query_column(model, scope_attr.as_str());
                            // A JSON-held column too: a value changed in place is only the reader's until the save.
                            let read = |attrs: &crate::det::HashSet<Symbol>| attrs.contains(scope_attr) || attrs.contains(&scope_col);
                            if encrypted_attrs.contains(scope_attr)
                                || (runtime_relation == super::RuntimeRelation::Present && (read(&temporal_attrs) || read(&serialized_attrs)))
                            {
                                for check in &mut produced {
                                    read_through_reader(check, scope_attr);
                                    if scope_col != *scope_attr {
                                        read_through_reader(check, &scope_col);
                                    }
                                }
                            }
                        }
                    }
                    // A column held unset for its presence check is validated
                    // in its nilable slot, as Rails validates the nil an
                    // unassigned attribute holds (its reader answers 0) —
                    // the validated attribute's, and a `scope:` column's.
                    for col in table.iter().flat_map(|t| t.columns.iter()).filter(|c| c.unset_until_assigned) {
                        let storage = super::schema::col_storage_name(col);
                        for check in &mut produced {
                            rename_ivar(check, &col.name, &storage);
                        }
                    }
                    // Rails reads the confirmation through its reader (`public_send("#{attr}_confirmation")`).
                    if matches!(rule, ValidationRule::Confirmation { .. }) {
                        let confirmation = Symbol::from(format!("{}_confirmation", v.attribute.as_str()));
                        for check in &mut produced {
                            read_through_reader(check, &confirmation);
                        }
                    }
                    if v.if_cond.is_some() || v.unless_cond.is_some() {
                        let body = if produced.len() == 1 {
                            produced.pop().unwrap()
                        } else {
                            seq(produced)
                        };
                        let adjusted_if = if has_persisted {
                            v.if_cond.clone()
                        } else {
                            v.if_cond.as_ref().map(strip_persisted_context_fallback)
                        };
                        produced = vec![with_condition_guard(body, &adjusted_if, &v.unless_cond)];
                    }
                    for mut check in produced {
                        // Each expanded check attributes to its `validates` line.
                        check.inherit_span(span);
                        stmts.push(check);
                    }
                }
            }
            crate::dialect::ModelBodyItem::Association { assoc, .. } => {
                // Rails 5+ default: every `belongs_to` requires the associated
                // record to exist before save, checked through the association
                // reader (`inline_belongs_to_check`).
                if let Association::BelongsTo {
                    name, foreign_key, optional: false, polymorphic, polymorphic_targets, foreign_type, ..
                } = assoc
                {
                    // A foreign key held unset for its presence check
                    // (`hold_unset_presence_columns`) is checked in its slot.
                    let held = table
                        .iter()
                        .flat_map(|t| t.columns.iter())
                        .find(|c| c.name == *foreign_key && c.unset_until_assigned)
                        .map(super::schema::col_storage_name);
                    // A polymorphic association whose implementors never
                    // resolved has no reader and no writer to synthesize
                    // (`associations::synth_methods`): its key pair is all
                    // the check can read. One that resolved is checked
                    // through its reader, which is where the writer keeps
                    // the record it was given.
                    // The writer keeps the record only on the Ruby family
                    // (`emit::ruby::library::apply_belongs_to_autosave`), and a
                    // strict target's polymorphic reader may be a stub that
                    // raises: there the key pair stays the check. A plain
                    // association's unsaved record leaves its key unset too,
                    // so there the Ruby family asks the reader alone.
                    let source = if !*polymorphic {
                        if runtime_relation == super::RuntimeRelation::Present && held.is_none() {
                            PresenceSource::ReaderOnly
                        } else {
                            PresenceSource::KeyAndReader
                        }
                    } else if polymorphic_targets.is_empty()
                        || runtime_relation != super::RuntimeRelation::Present
                    {
                        PresenceSource::Key
                    } else {
                        PresenceSource::Reader {
                            type_column: foreign_type
                                .clone()
                                .unwrap_or_else(|| Symbol::from(format!("{}_type", name.as_str()))),
                            classes: polymorphic_targets.iter().map(|t| t.0.as_str().to_string()).collect(),
                        }
                    };
                    // A stored zero is a valid key when the slot can hold nil.
                    let nil_slot = held.as_ref().or_else(|| {
                        (!*polymorphic && super::associations::nullable_integer_key(table, foreign_key))
                            .then_some(foreign_key)
                    });
                    let mut check =
                        inline_belongs_to_check(model_msgs, name, foreign_key, nil_slot, source);
                    let by_key = imported.then(|| {
                        let mut message = model_msgs.error(foreign_key.as_str(), "required", &Default::default());
                        message.kind = "blank".to_string();
                        if_with_nil_else(unset_key(foreign_key, table), errors_push(foreign_key.as_str(), message))
                    });
                    // `accepts_nested_attributes_for` (`ingest::nested_attributes`)
                    // builds the record before the save, which writes its id:
                    // Rails checks the object it built, so a pending one passes,
                    // and one marked for destruction fails.
                    if super::model_defines_instance_method(model, &Symbol::from(format!("__nested_{}_marked", name.as_str()))) {
                        check = skip_when_nested_pending(check, name);
                    } else if let marked = Symbol::from(format!("__autosave_{}_marked", name.as_str()))
                        && super::model_defines_instance_method(model, &marked)
                    {
                        check = fail_when_marked(check, marked);
                    }
                    if let Some(by_key) = by_key {
                        check = while_importing("_import_validating?", by_key, check);
                    }
                    check.inherit_span(span);
                    stmts.push(check);
                }
            }
            // Among the others where it stands, as Rails lists its errors.
            crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
                if let Some(attr) = validated_password(expr)
                    && !passwords_checked.contains(&attr)
                {
                    stmts.extend(secure_password_checks(model, &attr));
                    passwords_checked.push(attr);
                }
            }
            _ => {}
        }
    }

    // An ActiveModel class with no rule still has `errors`: `errors.add`
    // in its own methods needs the same surface a validating one gets.
    let active_model = model.parent.is_none() && includes_active_model_validations(model);
    if stmts.is_empty() && !active_model {
        return;
    }

    // Empty synth must not shadow a source `def validate`:
    // `push_user_methods` keeps Method synthesizers over source defs, so
    // pushing here would drop the user's body on the newly opened
    // ruleless ActiveModel path. Still emit the surface below.
    let source_validate =
        super::model_defines_instance_method(model, &Symbol::from("validate"));
    if !(stmts.is_empty() && source_validate) {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("validate"),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: seq(stmts),
            signature: Some(fn_sig(vec![], Ty::Nil)),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
    methods.extend(probes);

    // A validating model OUTSIDE the ActiveRecord hierarchy (`class
    // Search` + `include ActiveModel::Validations`, no superclass)
    // can't inherit `valid?`/`errors` from the runtime Base —
    // synthesize the same pair here. Skipped when the source defines
    // either name itself.
    if model.parent.is_none() {
        push_active_model_validation_surface(methods, model, models, errors_readers);
        // `ActiveModel::Validations` extends the class with `ActiveModel::Naming`. The ruby family's only, as a table's model has it.
        if runtime_relation == super::RuntimeRelation::Present
            && !model.methods().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "model_name")
        {
            methods.push(super::schema::model_name_method(model));
        }
    }
}

/// The validations `has_secure_password` adds unless it is written
/// with `validations: false` — the ones that make a password reset with
/// a mismatched confirmation FAIL, as the Rails 8 authentication
/// generator's PasswordsController and its test rely on:
///
///   errors << "Password can't be blank" if @password_digest blank
///   errors << "Password is too long" if @password.bytesize > 72
///   errors << "Password confirmation doesn't match Password"
///     if @password_confirmation given and != @password (allow_blank)
///
/// The plaintext ivars are the ones `lower::secure_password` writes.
fn secure_password_checks(model: &Model, attr: &Symbol) -> Vec<Expr> {
    let mut out = Vec::new();
    let human = model.human_attribute_name(attr.as_str());
    let msgs = Messages(Some(model), None, None, None, None);
    let plain = ivar(attr);
    let digest = ivar(&crate::lower::secure_password::digest_column(model, attr));
    let confirmation = ivar(&Symbol::from(format!("{}_confirmation", attr.as_str())));
    let blank = |e: Expr| bool_op(BoolOpKind::Or, send(e.clone(), "nil?", vec![]), send(e, "empty?", vec![]));
    let not = |e: Expr| Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(e), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false },
    );
    let present = |e: Expr| not(blank(e));
    out.push(if_with_nil_else(blank(digest), errors_push(attr.as_str(), msgs.error(attr.as_str(), "blank", &Default::default()))));
    out.push(if_with_nil_else(
        bool_op(
            BoolOpKind::And,
            present(plain.clone()),
            send(send(plain.clone(), "bytesize", vec![]), ">", vec![Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Int { value: 72 } },
            )]),
        ),
        errors_push(attr.as_str(), msgs.error(attr.as_str(), "password_too_long", &Default::default())),
    ));
    out.push(if_with_nil_else(
        bool_op(
            BoolOpKind::And,
            bool_op(BoolOpKind::And, present(plain.clone()), not(send(confirmation.clone(), "nil?", vec![]))),
            send(confirmation, "!=", vec![plain]),
        ),
        errors_push(&format!("{}_confirmation", attr.as_str()), msgs.error(
            &format!("{}_confirmation", attr.as_str()),
            "confirmation",
            &ErrorOpts { attribute: Some(human.clone()), ..Default::default() },
        )),
    ));
    out
}

/// The attribute a `has_secure_password` validates; none with `validations: false`, which is each declaration's own.
fn validated_password(expr: &Expr) -> Option<Symbol> {
    let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return None };
    if method.as_str() != "has_secure_password" {
        return None;
    }
    let off = args.iter().any(|a| matches!(&*a.node, ExprNode::Hash { entries, .. }
        if entries.iter().any(|(k, v)|
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "validations")
                && matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: false } }))));
    (!off).then(|| crate::lower::secure_password::declared_attr(args))
}

/// `ActiveModel::Model`'s attribute-hash constructor —
/// `Metadata.new(title: …, url: …)`, which the module supplies and
/// `ActiveModel::Validations` alone does NOT. campfire's
/// `Opengraph::Metadata` is built exactly once, by
/// `new attributes.merge(…)` in its own `from_url`, and without this
/// the call was "wrong number of arguments (given 1, expected 0)" —
/// the class had only Object's zero-arg `initialize`.
///
/// Assigns the attributes the model declares through `attr_*`, which is
/// what the module does: unknown keys raise `UnknownAttributeError` in
/// Rails, and dropping them here is the same shape as the permitted-
/// field ledger elsewhere rather than a silent write to nowhere.
///
/// Skipped when the source writes its own `initialize` — campfire's
/// `Opengraph::Location` does, and its one positional arg is the whole
/// point of that class.
pub(super) fn push_active_model_constructor(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    ancestor_defines_persisted: bool,
) {
    if !includes_active_model_model(model) {
        return;
    }
    let defines_initialize = model.body.iter().any(|item| matches!(
        item,
        crate::dialect::ModelBodyItem::Method { method, .. }
            if method.receiver == MethodReceiver::Instance && method.name.as_str() == "initialize"
    )) || methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "initialize");
    let defines_assign_attributes = model.body.iter().any(|item| matches!(
        item,
        crate::dialect::ModelBodyItem::Method { method, .. }
            if method.receiver == MethodReceiver::Instance && method.name.as_str() == "assign_attributes"
    )) || methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "assign_attributes");
    let mut names = super::markers::declared_attr_names(model);
    // `attribute :name, :type` (ActiveModel::Attributes) names, assigned
    // through their casting writers.
    let attribute_api: Vec<Symbol> =
        super::markers::attribute_api_decls(&model.body).into_iter().map(|(name, _)| name).collect();
    for name in &attribute_api {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    // Track effective (final) visibility per `foo=` setter: a later public
    // definition overrides an earlier private one, and vice versa.
    let mut effective_vis: crate::det::HashMap<Symbol, crate::dialect::MethodVisibility> =
        crate::det::HashMap::default();
    for m in methods.iter() {
        if m.receiver == MethodReceiver::Instance
            && let Some(stem) = m.name.as_str().strip_suffix('=')
        {
            effective_vis.insert(Symbol::from(stem), m.visibility);
        }
    }
    for item in &model.body {
        if let crate::dialect::ModelBodyItem::Method { method, .. } = item
            && method.receiver == MethodReceiver::Instance
            && let Some(stem) = method.name.as_str().strip_suffix('=')
        {
            effective_vis.insert(Symbol::from(stem), method.visibility);
        }
    }
    let is_public_writer = |sym: &Symbol| -> bool {
        effective_vis
            .get(sym)
            .is_none_or(|vis| *vis == crate::dialect::MethodVisibility::Public)
    };
    // Custom public 1-arg `def foo=` setters on the model body must be invoked
    // through `self.foo = ...` during `initialize` (matching `active_model_model`)
    // rather than bypassing them with direct `@foo = ...` ivar assignment.
    let mut custom_writers: Vec<Symbol> = Vec::new();
    for item in &model.body {
        let crate::dialect::ModelBodyItem::Method { method, .. } = item else { continue };
        if method.receiver != MethodReceiver::Instance
            || method.visibility != crate::dialect::MethodVisibility::Public
            || method.params.len() != 1
        {
            continue;
        }
        let Some(stem) = method.name.as_str().strip_suffix('=') else { continue };
        let mut chars = stem.chars();
        if !chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let sym = Symbol::from(stem);
        if is_public_writer(&sym) && !custom_writers.contains(&sym) {
            custom_writers.push(sym);
        }
    }
    for name in &custom_writers {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    if !defines_initialize && !names.is_empty() {
        // ONE definition of what the module's constructor is — the
        // library-class twin (`lower::active_model_model`) covers the
        // classes ingest cannot classify as tableless models (campfire's
        // `ActionText::Attachment::OpengraphEmbed`, which lives in `lib/`),
        // and the two must not drift into two constructors.
        let mut only_when_given: Vec<Symbol> =
            super::markers::attribute_api_defaults(&model.body).into_iter().map(|(name, _)| name).collect();
        // The parent's own writer (`PARENT_ACCESSORS`) is a custom one too: it runs only for a key that is given.
        only_when_given.extend(super::markers::parent_accessor_attributes(&model.body).into_iter().filter(|(_, _, writer)| *writer).map(|(name, _, _)| name));
        let mut through_writers = attribute_api.clone();
        for name in &custom_writers {
            if !through_writers.contains(name) {
                through_writers.push(name.clone());
            }
            if !only_when_given.contains(name) {
                only_when_given.push(name.clone());
            }
        }
        methods.push(crate::lower::active_model_model::attributes_initialize(
            &model.name,
            model.span,
            &names,
            &through_writers,
            &only_when_given,
        ));
    }
    // `ActiveModel::AttributeAssignment#assign_attributes`: synthesize even
    // when the class defines its own `initialize`, collecting only public
    // writers (`attr_accessor`, `attr_writer`, `attribute`, and public 1-arg
    // `def foo=`) — never `attr_reader`-only attributes or private setters.
    if !defines_assign_attributes {
        let mut assignable: Vec<Symbol> = Vec::new();
        for name in super::markers::attr_declared(model, false) {
            if is_public_writer(&name) && !assignable.contains(&name) {
                assignable.push(name);
            }
        }
        for name in &attribute_api {
            if is_public_writer(name) && !assignable.contains(name) {
                assignable.push(name.clone());
            }
        }
        for name in &custom_writers {
            if !assignable.contains(name) {
                assignable.push(name.clone());
            }
        }
        if !assignable.is_empty() || model.parent.is_none() {
            methods.push(crate::lower::active_model_model::attributes_assign_attributes(
                &model.name,
                model.span,
                &assignable,
            ));
        }
    }
    // `ActiveModel::API#persisted?` — a tableless model is not persisted
    // unless the class defines its own predicate (matching `active_model_model`).
    let defines_persisted = model.body.iter().any(|item| matches!(
        item,
        crate::dialect::ModelBodyItem::Method { method, .. }
            if method.receiver == MethodReceiver::Instance && method.name.as_str() == "persisted?"
    )) || methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "persisted?");
    if !defines_persisted && !ancestor_defines_persisted {
        methods.push(crate::lower::active_model_model::constant_predicate(
            &model.name,
            "persisted?",
            false,
        ));
    }
}

/// Bare `include ActiveModel::<leaf>` in the class body for any of `modules`.
fn includes_active_model(model: &Model, modules: &[&str]) -> bool {
    model.body.iter().any(|item| {
        let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { return false };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else {
            return false;
        };
        method.as_str() == "include"
            && args.iter().any(|a| matches!(&*a.node,
                ExprNode::Const { path } if path.len() == 2
                    && path[0].as_str() == "ActiveModel"
                    && modules.contains(&path[1].as_str())))
    })
}

/// `include ActiveModel::Validations` or `include ActiveModel::Model`
/// (which includes it) in the class body.
pub(crate) fn includes_active_model_validations(model: &Model) -> bool {
    includes_active_model(model, crate::dialect::ACTIVE_MODEL_VALIDATIONS)
}

/// `include ActiveModel::Model` in the class body. The narrower
/// `ActiveModel::Validations` brings `valid?`/`errors` and no
/// constructor, so the two are not interchangeable here.
pub(super) fn includes_active_model_model(model: &Model) -> bool {
    includes_active_model(model, crate::dialect::ACTIVE_MODEL_CONSTRUCTOR)
}

/// `before_validation` with Rails' `throw :abort`: the validations and `after_validation` are skipped, and `valid?` is false.
fn halting_before_validation() -> Option<Expr> {
    let src = "def halting\n  __before_validation_done = false\n  catch(:abort) do\n    before_validation\n    __before_validation_done = true\n  end\n  return false unless __before_validation_done\nend\n";
    crate::runtime_src::parse_methods(src).ok()?.pop().map(|m| m.body)
}

/// Whether anything in the model body throws.
fn throws(model: &Model) -> bool {
    fn walk(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "throw");
        e.node.for_each_child(&mut |c| found = found || walk(c));
        found
    }
    model.body.iter().any(|item| match item {
        crate::dialect::ModelBodyItem::Method { method, .. } => walk(&method.body),
        crate::dialect::ModelBodyItem::Unknown { expr, .. } => walk(expr),
        _ => false,
    })
}

/// The models under `model`, at any depth.
fn descendants<'a>(models: &'a [Model], model: &Model) -> Vec<&'a Model> {
    let mut found: Vec<&Model> = Vec::new();
    loop {
        let more: Vec<&Model> = models
            .iter()
            .filter(|m| m.parent.as_ref().is_some_and(|p| *p == model.name || found.iter().any(|f| f.name == *p)))
            .filter(|m| !found.iter().any(|f| f.name == m.name))
            .collect();
        if more.is_empty() {
            return found;
        }
        found.extend(more);
    }
}

/// Whether the model body declares `hook`, a method's name or a block: `push_callback_methods` writes either as a method
/// named after the hook.
fn declares_validation_hook(model: &Model, hook: crate::dialect::CallbackHook, name: &str) -> bool {
    model.body.iter().any(|item| match item {
        crate::dialect::ModelBodyItem::Callback { callback, .. } => callback.hook == hook,
        crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
            super::markers::block_callback_shape(expr).is_some_and(|shape| shape.hook_name == name)
        }
        _ => false,
    })
}

/// `valid?` + `errors` mirroring the runtime Base implementations,
/// for `include ActiveModel::Validations` classes with no superclass.
fn push_active_model_validation_surface(methods: &mut Vec<MethodDef>, model: &Model, models: &[Model], errors_readers: ErrorsReaders) {
    let defines = |name: &str| {
        model.body.iter().any(|item| matches!(
            item,
            crate::dialect::ModelBodyItem::Method { method, .. } if method.name.as_str() == name
        ))
    };
    let span = model.span;
    let errors_read = || Expr::new(span, ExprNode::Ivar { name: Symbol::from("errors") });
    let defines_instance = |name: &str| {
        model.body.iter().any(|item| matches!(
            item,
            crate::dialect::ModelBodyItem::Method { method, .. }
                if method.name.as_str() == name && method.receiver == MethodReceiver::Instance
        ))
    };
    let ctx_ty = Ty::Union { variants: vec![Ty::Sym, Ty::Nil].into() };
    let ctx_param = || crate::dialect::Param::with_default(
        Symbol::from("context"),
        Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
    );
    let ctx_opt_sig = || {
        Ty::Fn(Box::new(crate::ty::FnTy {
            params: vec![crate::ty::Param {
                name: Symbol::from("context"),
                ty: ctx_ty.clone().into(),
                kind: crate::ty::ParamKind::Optional,
            }]
            .into(),
            block: None,
            ret: std::sync::Arc::new(Ty::Bool),
            effects: crate::effect::EffectSet::pure(),
        }))
    };
    let ctx_var = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("context") });
    let call_valid_for_context = || {
        let send_bare = |method: &str, args: Vec<Expr>| {
            Expr::new(
                span,
                ExprNode::Send { recv: None, method: Symbol::from(method), args, block: None, parenthesized: true },
            )
        };
        Expr::new(
            span,
            ExprNode::If {
                cond: Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(ctx_var()),
                        method: Symbol::from("nil?"),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                ),
                then_branch: send_bare("valid?", Vec::new()),
                else_branch: send_bare("valid?", vec![ctx_var()]),
            },
        )
    };
    if !defines_instance("validation_context") {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("validation_context"),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: Expr::new(span, ExprNode::Ivar { name: Symbol::from("validation_context") }),
            signature: Some(fn_sig(vec![], ctx_ty.clone())),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
    if !defines_instance("valid?") {
        // `before_validation :sanitize_fields` runs INSIDE `valid?` for
        // an ActiveModel class (`ActiveModel::Validations::Callbacks`),
        // not on save — there is no save. The callback method is
        // synthesized by `push_callback_methods`, and nothing called
        // it: campfire's `Opengraph::Metadata` sanitizes its title and
        // description there, so the raw `<script>` survived into the
        // record and three tests read it back.
        //
        // Ordered first, which is what the name says and what the
        // sanitize case needs — the presence checks below must see the
        // sanitized values.
        let prev_var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("__prev_validation_context") });
        let save_prev = Expr::new(
            span,
            ExprNode::Assign {
                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("__prev_validation_context") },
                value: Expr::new(span, ExprNode::Ivar { name: Symbol::from("validation_context") }),
            },
        );
        let mut try_stmts: Vec<Expr> = vec![Expr::new(
            span,
            ExprNode::Assign {
                target: crate::expr::LValue::Ivar { name: Symbol::from("validation_context") },
                value: ctx_var(),
            },
        )];
        // Asked of the model BODY, not of `methods`: this pass runs
        // before `push_callback_methods` synthesizes the callback (847
        // vs 890 in mod.rs), so the method does not exist yet — and
        // reordering the two to suit this read would be the tail
        // wagging the dog.
        let run_hook = |name: &str| {
            Expr::new(
                span,
                ExprNode::Send { recv: None, method: Symbol::from(name), args: Vec::new(), block: None, parenthesized: false },
            )
        };
        let reset = |name: &str| {
            Expr::new(
                span,
                ExprNode::Assign {
                    target: crate::expr::LValue::Ivar { name: Symbol::from(name) },
                    value: Expr::new(
                        span,
                        ExprNode::Array { elements: vec![], style: ArrayStyle::default() },
                    ),
                },
            )
        };
        // Ahead of the hook, as in Rails: an error it adds stands beside the validations'.
        try_stmts.push(reset("errors"));
        try_stmts.push(reset("error_details"));
        // Not this class's callbacks alone: a subclass inherits this `valid?`, and its own are run by it.
        let family = descendants(models, model);
        let mut declared = |hook: crate::dialect::CallbackHook, name: &str| {
            let own = declares_validation_hook(model, hook, name);
            let below = family.iter().any(|m| declares_validation_hook(m, hook, name));
            if below && !own && !defines_instance(name) {
                super::markers::fold_into_or_push(methods, model, name, super::nil_lit());
            }
            own || below
        };
        if declared(crate::dialect::CallbackHook::BeforeValidation, "before_validation") {
            // The halt only where the class throws one: no strict target has `catch`.
            match std::iter::once(model).chain(family.iter().copied()).any(throws).then(halting_before_validation).flatten() {
                Some(halting) => try_stmts.push(halting),
                None => try_stmts.push(run_hook("before_validation")),
            }
        }
        try_stmts.extend(vec![
            Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("validate"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            ),
            Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(errors_read()),
                    method: Symbol::from("empty?"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            ),
        ]);
        if declared(crate::dialect::CallbackHook::AfterValidation, "after_validation") {
            // Rails answers what the validations found, not what the callback adds to `errors`.
            let found = try_stmts.pop().expect("the answer");
            let name = Symbol::from("__validations_passed");
            try_stmts.push(Expr::new(
                span,
                ExprNode::Assign { target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: name.clone() }, value: found },
            ));
            try_stmts.push(run_hook("after_validation"));
            try_stmts.push(Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name }));
        }
        let restore_prev = Expr::new(
            span,
            ExprNode::Assign {
                target: crate::expr::LValue::Ivar { name: Symbol::from("validation_context") },
                value: prev_var,
            },
        );
        let protected = Expr::new(
            span,
            ExprNode::BeginRescue {
                body: seq(try_stmts),
                rescues: Vec::new(),
                else_branch: None,
                ensure: Some(Box::new(restore_prev)),
                implicit: false,
            },
        );
        let body = seq(vec![save_prev, protected]);
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("valid?"),
            receiver: MethodReceiver::Instance,
            params: vec![ctx_param()],
            body,
            signature: Some(ctx_opt_sig()),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: true,
            block_param: None,
        });
    }
    if !defines_instance("invalid?") {
        let body = Expr::new(
            span,
            ExprNode::If {
                cond: call_valid_for_context(),
                then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: false } }),
                else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
            },
        );
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("invalid?"),
            receiver: MethodReceiver::Instance,
            params: vec![ctx_param()],
            body,
            signature: Some(ctx_opt_sig()),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: true,
            block_param: None,
        });
    }
    // Rails' `validate!`: `valid? || raise ActiveModel::ValidationError`, whose message joins the full messages.
    // Not a `def self.validate!`: the instance method is what Rails defines, and the class-side one leaves it.
    if !defines_instance("validate!") {
        let send = |recv: Option<Expr>, method: &str, args: Vec<Expr>| {
            Expr::new(span, ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: true })
        };
        let lit_str = |s: &str| Expr::new(span, ExprNode::Lit { value: Literal::Str { value: s.to_string() } });
        let invalid_prefix = model
            .i18n
            .catalog()
            .lookup("activemodel.errors.messages.model_invalid")
            .or_else(|| model.i18n.catalog().lookup("errors.messages.model_invalid"))
            .and_then(|t| t.strip_suffix("%{errors}"))
            .unwrap_or("Validation failed: ");
        let message = send(Some(lit_str(invalid_prefix)), "+", vec![send(Some(send(None, "errors", vec![])), "join", vec![lit_str(", ")])]);
        let error = send(
            Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from(""), Symbol::from("ActiveModel"), Symbol::from("ValidationError")] })),
            "new",
            vec![message, Expr::new(span, ExprNode::SelfRef)],
        );
        let body = Expr::new(span, ExprNode::If {
            cond: call_valid_for_context(),
            then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
            else_branch: send(None, "raise", vec![error]),
        });
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("validate!"),
            receiver: MethodReceiver::Instance,
            params: vec![ctx_param()],
            body,
            signature: Some(ctx_opt_sig()),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: true,
            block_param: None,
        });
    }
    if !defines("errors") {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("errors"),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: errors_reader(span, errors_readers, "errors", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
            signature: Some(fn_sig(vec![], Ty::Array { elem: std::sync::Arc::new(Ty::Str) })),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
    if !defines("error_details") {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("error_details"),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: errors_reader(span, errors_readers, "error_details", crate::lower::errors_add::error_details_ty()),
            signature: Some(fn_sig(vec![], crate::lower::errors_add::error_details_ty())),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
    if !defines_instance("errors_json") {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("errors_json"),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: errors_json_body(span, errors_readers),
            signature: Some(fn_sig(vec![], errors_json_ty())),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
    for (name, message) in [("error_messages_for", "message"), ("error_full_messages_for", "full_message")] {
        if defines(name) {
            continue;
        }
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from(name),
            receiver: MethodReceiver::Instance,
            params: vec![crate::dialect::Param::positional(Symbol::from("attribute"))],
            body: error_messages_for_body(span, errors_readers, message),
            signature: Some(fn_sig(vec![(Symbol::from("attribute"), Ty::Str)], Ty::Array { elem: std::sync::Arc::new(Ty::Str) })),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}

/// `@<name> ||= []`, created on first read as Rails' `errors` is, so an
/// `errors.add` before any `valid?` has a list to add to; `@<name>` for
/// `ErrorsReaders::FieldRead`.
fn errors_reader(span: Span, errors_readers: ErrorsReaders, name: &str, ty: Ty) -> Expr {
    if errors_readers == ErrorsReaders::FieldRead {
        return Expr::new(span, ExprNode::Ivar { name: Symbol::from(name) });
    }
    let mut empty = Expr::new(span, ExprNode::Array { elements: vec![], style: ArrayStyle::default() });
    empty.ty = Some(ty.clone());
    let mut read = Expr::new(
        span,
        ExprNode::OpAssign {
            target: crate::expr::LValue::Ivar { name: Symbol::from(name) },
            op: crate::expr::OpAssignOp::OrOr,
            value: empty,
        },
    );
    read.ty = Some(ty);
    read
}

pub(super) fn errors_json_ty() -> Ty {
    Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(Ty::Str) }) }
}

/// `out = {}; error_details.each { |e| out[e.attribute] = error_messages_for(e.attribute) }; out`, which
/// `ActiveRecord::Base#errors_json` is in the shared runtime.
fn errors_json_body(span: Span, errors_readers: ErrorsReaders) -> Expr {
    let typed = |node: ExprNode, ty: Ty| {
        let mut e = Expr::new(span, node);
        e.ty = Some(ty);
        e
    };
    let call = |recv: Option<Expr>, method: &str, args: Vec<Expr>, ty: Ty| {
        typed(ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: true }, ty)
    };
    let str_array = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    let out = || typed(ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("out") }, errors_json_ty());
    let attribute = || {
        let error = typed(
            ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("e") },
            Ty::Class { id: ClassId(Symbol::from("ActiveRecord::ErrorDetail")), args: vec![].into() },
        );
        typed(ExprNode::Send { recv: Some(error), method: Symbol::from("attribute"), args: vec![], block: None, parenthesized: false }, Ty::Str)
    };
    let messages = call(Some(Expr::new(span, ExprNode::SelfRef)), "error_messages_for", vec![attribute()], str_array.clone());
    // The Send an app's own `out[key] = value` is read as, which every target writes.
    let store = typed(
        ExprNode::Send { recv: Some(out()), method: Symbol::from("[]="), args: vec![attribute(), messages], block: None, parenthesized: false },
        str_array,
    );
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: vec![Symbol::from("e")],
            block_param: None,
            block_locals: Vec::new(),
            body: store,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let details_read = match errors_readers {
        ErrorsReaders::FieldRead => ExprNode::Ivar { name: Symbol::from("error_details") },
        ErrorsReaders::CreatedOnFirstRead => {
            ExprNode::Send { recv: None, method: Symbol::from("error_details"), args: vec![], block: None, parenthesized: false }
        }
    };
    let each = typed(
        ExprNode::Send {
            recv: Some(typed(details_read, crate::lower::errors_add::error_details_ty())),
            method: Symbol::from("each"),
            args: vec![],
            block: Some(block),
            parenthesized: false,
        },
        crate::lower::errors_add::error_details_ty(),
    );
    let init = Expr::new(
        span,
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("out") },
            value: typed(ExprNode::Hash { entries: vec![], kwargs: false }, errors_json_ty()),
        },
    );
    typed(ExprNode::Seq { exprs: vec![init, each, out()] }, errors_json_ty())
}

/// `out = []; error_details.each { |e| out << e.<message> if e.attribute == attribute }; out`,
/// the body `ActiveRecord::Base#error_messages_for` (`message`) and
/// `#error_full_messages_for` (`full_message`) have in the shared runtime
/// (`@error_details.each` for `ErrorsReaders::FieldRead`). The ruby family answers the full
/// messages frozen, as its connection.rb reopen does; a strict target has no frozen Array.
fn error_messages_for_body(span: Span, errors_readers: ErrorsReaders, message: &str) -> Expr {
    let str_array = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    let typed = |node: ExprNode, ty: Ty| {
        let mut e = Expr::new(span, node);
        e.ty = Some(ty);
        e
    };
    let var = |name: &str, ty: Ty| typed(ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(name) }, ty);
    let call = |recv: Expr, method: &str, args: Vec<Expr>, ty: Ty| {
        typed(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: false }, ty)
    };
    let error_ty = Ty::Class { id: ClassId(Symbol::from("ActiveRecord::ErrorDetail")), args: vec![].into() };
    let error = || var("e", error_ty.clone());
    let picked = typed(
        ExprNode::If {
            cond: call(call(error(), "attribute", vec![], Ty::Str), "==", vec![var("attribute", Ty::Str)], Ty::Bool),
            then_branch: call(var("out", str_array.clone()), "<<", vec![call(error(), message, vec![], Ty::Str)], str_array.clone()),
            else_branch: typed(ExprNode::Lit { value: Literal::Nil }, Ty::Nil),
        },
        Ty::Nil,
    );
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: vec![Symbol::from("e")],
            block_param: None,
            block_locals: Vec::new(),
            body: picked,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let details_read = match errors_readers {
        ErrorsReaders::FieldRead => ExprNode::Ivar { name: Symbol::from("error_details") },
        ErrorsReaders::CreatedOnFirstRead => {
            ExprNode::Send { recv: None, method: Symbol::from("error_details"), args: vec![], block: None, parenthesized: false }
        }
    };
    let details = typed(details_read, crate::lower::errors_add::error_details_ty());
    let each = typed(
        ExprNode::Send { recv: Some(details), method: Symbol::from("each"), args: vec![], block: Some(block), parenthesized: false },
        crate::lower::errors_add::error_details_ty(),
    );
    let init = Expr::new(
        span,
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("out") },
            value: typed(ExprNode::Array { elements: vec![], style: ArrayStyle::default() }, str_array.clone()),
        },
    );
    let answer = if message == "full_message" && errors_readers == ErrorsReaders::CreatedOnFirstRead {
        call(var("out", str_array.clone()), "freeze", vec![], str_array)
    } else {
        var("out", str_array)
    };
    seq(vec![init, each, answer])
}

/// Produce the list of helper-call expressions for one `ValidationRule` on
/// `attr`. Each helper is `<helper>(:attr, @attr [, kwargs])` — the value
/// is passed positionally so the runtime helper sees a concretely-typed
/// `value` parameter (no block-yield, no `instance_variable_get`).
fn validation_rule_to_calls(
    msgs: Messages,
    attr: &Symbol,
    rule: &ValidationRule,
    attr_ty: Option<&Ty>,
    runtime_relation: super::RuntimeRelation,
) -> Vec<Expr> {
    match rule {
        ValidationRule::Presence => vec![inline_presence_check(msgs, attr, attr_ty, runtime_relation)],
        ValidationRule::Absence => vec![inline_absence_check(msgs, attr, attr_ty, runtime_relation)],
        ValidationRule::Confirmation { case_sensitive } => vec![inline_confirmation_check(msgs, attr, *case_sensitive != Some(false), attr_ty)],
        ValidationRule::Acceptance { accept, allow_nil } => {
            vec![inline_acceptance_check(msgs, attr, accept, *allow_nil != Some(false), attr_ty, runtime_relation)]
        }
        ValidationRule::Length { min, max, is, message, allow_nil } => inline_length_check(
            msgs,
            attr,
            min.map(|n| n as usize),
            max.map(|n| n as usize),
            is.map(|n| n as usize),
            message.as_deref(),
            attr_ty,
            *allow_nil,
        ),
        ValidationRule::Format { pattern, flags, without, allow_nil, allow_blank } => skip_nil_or_blank(
            vec![inline_format_check(
                msgs,
                attr,
                pattern,
                flags,
                *without,
                attr_ty,
                *allow_nil == Some(true) || *allow_blank == Some(true),
                runtime_relation,
            )],
            attr,
            attr_ty,
            *allow_nil,
            *allow_blank,
            runtime_relation,
        ),
        ValidationRule::Numericality { only_integer, gt, lt, gte, lte, eq, other_than, allow_nil, allow_blank, in_range, read_bounds } => skip_nil_or_blank(
            inline_numericality_check(msgs, attr, *only_integer, [*gt, *gte, *eq, *lt, *lte, *other_than], in_range.as_ref(), read_bounds),
            attr,
            attr_ty,
            *allow_nil,
            *allow_blank,
            runtime_relation,
        ),
        ValidationRule::Inclusion { values, range } if range.is_none() && is_array_ty(attr_ty) => {
            vec![inline_set_call_check(msgs, attr, &literal_list(values), false, attr_ty)]
        }
        ValidationRule::Exclusion { values, range } if range.is_none() && is_array_ty(attr_ty) => {
            vec![inline_set_call_check(msgs, attr, &literal_list(values), true, attr_ty)]
        }
        ValidationRule::Inclusion { values, range } => {
            vec![inline_inclusion_check(msgs, attr, values, range.as_ref())]
        }
        ValidationRule::Exclusion { values, range } => {
            vec![inline_exclusion_check(msgs, attr, values, range.as_ref())]
        }
        ValidationRule::InclusionCall { set } => vec![inline_set_call_check(msgs, attr, set, false, attr_ty)],
        ValidationRule::Comparison { checks } => vec![inline_comparison_check(msgs, attr, checks)],
        ValidationRule::ExclusionCall { set } => vec![inline_set_call_check(msgs, attr, set, true, attr_ty)],
        // `validate :validate_url` — a method the model defines, which
        // adds to `errors` itself. The synthesized `validate` just
        // calls it; everything else about the shape (when it runs, what
        // `valid?` does with `errors` afterwards) is already the same
        // for a rule-derived check.
        ValidationRule::Custom { method, if_method, unless_method } => {
            let bare = |m: &Symbol| {
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: None,
                        method: m.clone(),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                )
            };
            // `if: :pred` / `unless: :pred` guard the call, as Rails'
            // callback conditions do.
            vec![with_method_guard(bare(method), if_method, unless_method)]
        }
        ValidationRule::Uniqueness { .. } => {
            // Not yet exercised by real-blog; lands when a fixture forces the issue.
            Vec::new()
        }
    }
}

/// Inline `belongs_to` presence check (Rails 5+ default — every
/// non-optional `belongs_to` requires the associated record to
/// exist). Generates the IR equivalent of:
///   if @article_id.nil? || @article_id == 0 || article.nil?
///     errors << "article must exist"
///   end
/// THROUGH THE READER, as Rails' `validates_presence_of :article`
/// (what `belongs_to` declares, `message: :required`) reads the
/// association: a target already loaded or assigned (`message.room =
/// room`, `creator: Current.user`) costs no query, and one that is not
/// is loaded once and kept for the save's later reads (a `touch: true`
/// cascade). The reader goes by the association's `primary_key:`, and
/// a foreign-key write clears what it holds, so a reassigned key is
/// checked afresh. An `exists?` probe here asked the database again
/// for every save, inside the save's transaction, which holds SQLite's
/// one write lock while it runs.
///
/// A POLYMORPHIC association keeps only the first two terms. The class
/// to query is in the row's `<assoc>_type` COLUMN, and `target` for a
/// polymorphic belongs_to is the assoc-name phantom (`Record` for
/// `belongs_to :record`). Its type-switched reader keeps no target the
/// writer assigned, so asking it would fail a save of a record Rails
/// checks as present (one the scope hides, or not yet saved). Without the
/// existence half the check never fails a save Rails would pass, and
/// passes one whose key names a missing or scoped-out row, which Rails
/// fails: the id-presence half catches the common error (an unset owner).
/// Inline `validates :attr, uniqueness: …`, as Rails 8.1's
/// `UniquenessValidator` queries (on a target with the runtime Relation):
///   if Model.unscoped.where(attr: @attr).not(<pk>: @<pk>)[.where(scope_col: @scope_col)…].exists?
///     errors << "attr has already been taken"
///   end
/// `case_sensitive: false` compares `LOWER(table.attr) = LOWER(?)`, except
/// for a nil value, which Rails compares `IS NULL` either way. A nil value
/// is checked like any other (two nils collide) unless `allow_nil:`, and a
/// blank one (nil, or empty once stripped) unless `allow_blank:`. The `not(<pk>: @<pk>)` is Rails'
/// persisted-record exclusion, by the model's declared primary key (`"codes"."code" != ?`
/// under `self.primary_key = "code"`, even beside an `id` column); on a new record it is `<pk> IS NOT NULL`,
/// which every stored row satisfies, so the answer is the same. A `scope:`
/// naming a `belongs_to` reads its foreign key (and type column when
/// polymorphic), as Rails resolves it, and so does the validated attribute
/// itself when it names a non-polymorphic `belongs_to` (`validates
/// :reblog, uniqueness:` queries `reblog_of_id`; the error stays on
/// `reblog`).
/// The strict targets' uniqueness check: `validate` asks the probe
/// (`adapter_emit::uniqueness`), skipping a nil value under `allow_nil:`
/// and a blank one under `allow_blank:`, as `inline_uniqueness_check`
/// does on the runtime Relation.
fn strict_uniqueness_check(
    msgs: Messages,
    attr: &Symbol,
    column: &Symbol,
    probe: Symbol,
    nilable: bool,
    slot_ty: Option<&Ty>,
    allow_nil: bool,
    allow_blank: bool,
) -> Expr {
    let mut taken = with_bool(Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: None, method: probe, args: vec![], block: None, parenthesized: false },
    ));
    let value = ivar(column);
    let not = |e: Expr| {
        with_bool(Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(e), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false },
        ))
    };
    let is_nil = || with_bool(send(value.clone(), "nil?", vec![]));
    if allow_blank {
        // Narrowed past its `nil?` (Swift reads an optional String's
        // `strip` no other way); a number is blank only when nil.
        let blank = with_bool(allow_blank_cond(column, slot_ty, super::RuntimeRelation::Absent));
        taken = with_bool(bool_op(BoolOpKind::And, not(blank), taken));
    } else if allow_nil && nilable {
        taken = with_bool(bool_op(BoolOpKind::And, not(is_nil()), taken));
    }
    let push_err = errors_push(attr.as_str(), msgs.error(attr.as_str(), "taken", &Default::default()));
    if_with_nil_else(taken, push_err)
}

fn with_bool(e: Expr) -> Expr {
    crate::lower::typing::with_ty(e, Ty::Bool)
}

fn has_covering_unique_index(table: Option<&crate::schema::Table>, cols: &[Symbol]) -> bool {
    let Some(table) = table else { return false };
    table.indexes.iter().any(|idx| {
        idx.unique
            && idx.predicate.is_none()
            && idx.expression.is_none()
            && !idx.columns.is_empty()
            && idx.columns.iter().all(|c| cols.contains(c))
    })
}

fn inline_uniqueness_check(
    msgs: Messages,
    model: &Model,
    table: Option<&crate::schema::Table>,
    primary_key: &Symbol,
    attr: &Symbol,
    scope: &[Symbol],
    case_sensitive: bool,
    allow_nil: bool,
    allow_blank: bool,
    conditions: Option<&crate::dialect::UniquenessConditions>,
    cond_idx: usize,
) -> Expr {
    let sym = |name: &str| {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } })
    };
    let hash = |key: &str, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Hash { entries: vec![(sym(key), value)], kwargs: true })
    };
    let finder = Expr::new(
        Span::synthetic(),
        ExprNode::Const { path: model.name.0.as_str().split("::").map(Symbol::from).collect() },
    );
    // `Model.unscoped`, as Rails' UniquenessValidator builds its query on
    // `finder_class.unscoped`: a row a `default_scope` hides still collides.
    let finder = send(finder, "unscoped", vec![]);
    // An attribute naming a `belongs_to` compares its foreign key, as
    // Rails' `bind_attribute` resolves it (`where(reblog: r)` is
    // `"reblog_of_id" = r.id`), and the value read is that key. Ingest
    // keeps a polymorphic one a gap: Rails raises computing its class.
    // An `alias_attribute` compares its column: `bind_attribute` resolves it too.
    let foreign_key = model.associations().find_map(|a| match a {
        Association::BelongsTo { name, foreign_key, polymorphic: false, .. } if name == attr => Some(foreign_key.clone()),
        _ => None,
    });
    // An alias's value is what its reader answers (Rails' `read_attribute_for_validation`): `@<alias>`, which the
    // caller reads through the reader, as it does any attribute the model writes one for.
    let value = ivar(foreign_key.as_ref().unwrap_or(attr));
    let association = foreign_key.is_some();
    let column = foreign_key.unwrap_or_else(|| query_column(model, attr.as_str()));
    // `case_sensitive: false` lowers a String comparison, a String foreign
    // key's too (Rails: `LOWER("tickets"."code_ref") = LOWER(?)`). An
    // Integer key compares as an id: Rails' `LOWER` over it answers the same.
    let string_key = match model.attributes.fields.get(&column) {
        Some(Ty::Str) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| matches!(v, Ty::Str)),
        _ => false,
    };
    // Encrypted columns store ciphertext in SQL, so `LOWER(col) = LOWER(?)`
    // would compare ciphertext against plaintext. With `deterministic: true,
    // downcase: true`, encrypted equality already enforces case-insensitive
    // uniqueness (and respects `extend_queries`). Other encrypted columns with
    // `case_sensitive: false` are refused by `encrypts_diagnostics` and also
    // avoid emitting `LOWER(...)` here.
    let encrypted_decl = crate::lower::encrypts::encrypts_decls(model)
        .into_iter()
        .find(|d| d.column == column);
    let mut relation = if case_sensitive || (association && !string_key) || encrypted_decl.is_some() {
        send(finder, "where", vec![hash(column.as_str(), value.clone())])
    } else {
        let lowered = Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: Literal::Str {
                    value: format!("LOWER({}.{}) = LOWER(?)", model.table.0.as_str(), column.as_str()),
                },
            },
        );
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: send(value.clone(), "nil?", vec![]),
                then_branch: send(finder.clone(), "where", vec![hash(column.as_str(), value.clone())]),
                else_branch: send(finder, "where", vec![lowered, value.clone()]),
            },
        )
    };
    relation = if table.is_some_and(|table| crate::lower::composite_key::columns(model, table).is_some()) {
        send(relation, "excluding_row", vec![Expr::new(Span::synthetic(), ExprNode::SelfRef)])
    } else {
        send(relation, "not", vec![hash(primary_key.as_str(), ivar(primary_key))])
    };
    let mut dirty_cols: Vec<Symbol> = vec![column.clone()];
    for name in scope {
        let columns: Vec<Symbol> = match model.associations().find(|a| {
            matches!(a, Association::BelongsTo { name: n, .. } if n == name)
        }) {
            Some(Association::BelongsTo { foreign_key, polymorphic, foreign_type, .. }) => {
                let mut cols = vec![foreign_key.clone()];
                if *polymorphic {
                    cols.push(foreign_type.clone().unwrap_or_else(|| Symbol::from(format!("{}_type", name.as_str()).as_str())));
                }
                cols
            }
            _ => vec![query_column(model, name.as_str())],
        };
        for column in columns {
            if !dirty_cols.contains(&column) {
                dirty_cols.push(column.clone());
            }
            relation = send(relation, "where", vec![hash(column.as_str(), ivar(&column))]);
        }
    }
    let not = |e: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(e), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false },
        )
    };
    let push_err = errors_push(attr.as_str(), msgs.error(attr.as_str(), "taken", &Default::default()));
    let skip_guard = if allow_blank {
        // `blank?` spelled out (`nil?` or empty once stripped): the Spinel
        // runtime's String has no ActiveSupport `blank?`.
        let blank = match model.attributes.fields.get(&column) {
            // (an empty Hash or Array is blank too)
            Some(ty) if !association && may_hold_collection(Some(ty)) => blank_cond(attr, Some(ty), super::RuntimeRelation::Present),
            _ => bool_op(
                BoolOpKind::Or,
                send(value.clone(), "nil?", vec![]),
                send(send(send(value.clone(), "to_s", vec![]), "strip", vec![]), "empty?", vec![]),
            ),
        };
        Some(not(blank))
    } else if allow_nil {
        Some(not(send(value.clone(), "nil?", vec![])))
    } else {
        None
    };
    if let Some(cond) = conditions {
        let rel_name = Symbol::from(format!("__uniqueness_rel_{cond_idx}"));
        let rel_var = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: crate::ident::VarId(0), name: rel_name.clone() },
        );
        let assign_rel = |rhs: Expr| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: rel_name.clone() },
                    value: rhs,
                },
            )
        };
        let mut stmts = vec![assign_rel(relation)];
        let renames = collect_uniqueness_condition_renames(&cond.body, cond.param.as_ref(), cond_idx);
        if let Some(param) = cond.param.as_ref() {
            let local = renames
                .get(param)
                .cloned()
                .unwrap_or_else(|| Symbol::from(format!("__uniqueness_{cond_idx}_{}", param.as_str())));
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: local },
                    value: Expr::new(Span::synthetic(), ExprNode::SelfRef),
                },
            ));
        }
        let scoped = rewrite_uniqueness_conditions(&cond.body, &renames, &rel_name);
        if let ExprNode::Seq { mut exprs } = *scoped.node {
            if let Some(last) = exprs.pop() {
                stmts.extend(exprs);
                stmts.push(assign_rel(last));
            }
        } else {
            stmts.push(assign_rel(scoped));
        }
        stmts.push(if_with_nil_else(send(rel_var, "exists?", vec![]), push_err));
        let check = seq(stmts);
        return match skip_guard {
            Some(guard) => if_with_nil_else(guard, check),
            None => check,
        };
    }
    // Match Rails 8.1's uniqueness skip optimization: on a persisted record
    // without `conditions:`, skip the uniqueness query only when a covering
    // non-partial unique index enforces the columns, the check is
    // case-sensitive, no validated/scope value is nil (SQL NULLs don't
    // collide in unique indexes), and none of the validated/scope columns
    // changed since load/last save.
    let mut taken = send(relation, "exists?", vec![]);
    if let Some(guard) = skip_guard {
        taken = bool_op(BoolOpKind::And, guard, taken);
    }
    if case_sensitive && has_covering_unique_index(table, &dirty_cols) {
        let mut dirty_guard = send(super::self_ref(), "new_record?", vec![]);
        for col in &dirty_cols {
            let col_lit = Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Str { value: col.as_str().to_string() } },
            );
            dirty_guard = bool_op(BoolOpKind::Or, dirty_guard, send(ivar(col), "nil?", vec![]));
            dirty_guard = bool_op(BoolOpKind::Or, dirty_guard, send(super::self_ref(), "attribute_changed?", vec![col_lit]));
        }
        taken = bool_op(BoolOpKind::And, dirty_guard, taken);
    }
    if_with_nil_else(taken, push_err)
}

/// Collect every local variable bound at the condition lambda's own lexical
/// scope (the optional parameter plus any local bound by assignment, rescue,
/// or pattern match outside shadowing nested lambdas) and assign each a fresh
/// per-condition name so multiple uniqueness conditions in the same `validate`
/// method never share local state.
fn collect_uniqueness_condition_renames(
    body: &Expr,
    param: Option<&Symbol>,
    cond_idx: usize,
) -> crate::det::HashMap<Symbol, Symbol> {
    use crate::det::{HashMap, HashSet};
    use crate::expr::{HashRest, LValue, MatchPattern, Pattern};

    fn record(name: &Symbol, shadowed: &HashSet<Symbol>, out: &mut HashSet<Symbol>) {
        if !shadowed.contains(name) {
            out.insert(name.clone());
        }
    }
    fn collect_lvalue(lv: &LValue, shadowed: &HashSet<Symbol>, out: &mut HashSet<Symbol>) {
        match lv {
            LValue::Var { name, .. } => record(name, shadowed, out),
            LValue::Attr { recv, .. } => collect_expr(recv, shadowed, out),
            LValue::Index { recv, index } => {
                collect_expr(recv, shadowed, out);
                collect_expr(index, shadowed, out);
            }
            LValue::Ivar { .. } | LValue::Const { .. } => {}
        }
    }
    fn collect_pattern(pat: &Pattern, shadowed: &HashSet<Symbol>, out: &mut HashSet<Symbol>) {
        match pat {
            Pattern::Wildcard | Pattern::Lit { .. } => {}
            Pattern::Bind { name } => record(name, shadowed, out),
            Pattern::Array { elems, rest } => {
                for p in elems {
                    collect_pattern(p, shadowed, out);
                }
                if let Some(r) = rest {
                    record(r, shadowed, out);
                }
            }
            Pattern::Record { fields, .. } => {
                for (_, p) in fields {
                    collect_pattern(p, shadowed, out);
                }
            }
            Pattern::Expr { expr } => collect_expr(expr, shadowed, out),
        }
    }
    fn collect_match_pattern(pat: &MatchPattern, shadowed: &HashSet<Symbol>, out: &mut HashSet<Symbol>) {
        match pat {
            MatchPattern::Nil => {}
            MatchPattern::Value { expr } => collect_expr(expr, shadowed, out),
            MatchPattern::Bind { name } => record(name, shadowed, out),
            MatchPattern::Capture { pattern, name } => {
                collect_match_pattern(pattern, shadowed, out);
                record(name, shadowed, out);
            }
            MatchPattern::Alt { alternatives } => {
                for a in alternatives {
                    collect_match_pattern(a, shadowed, out);
                }
            }
            MatchPattern::Array { constant, pre, rest, post } => {
                if let Some(c) = constant {
                    collect_expr(c, shadowed, out);
                }
                for p in pre.iter().chain(post.iter()) {
                    collect_match_pattern(p, shadowed, out);
                }
                if let Some(Some(r)) = rest {
                    record(r, shadowed, out);
                }
            }
            MatchPattern::Find { constant, pre_rest, middle, post_rest } => {
                if let Some(c) = constant {
                    collect_expr(c, shadowed, out);
                }
                if let Some(r) = pre_rest {
                    record(r, shadowed, out);
                }
                for p in middle {
                    collect_match_pattern(p, shadowed, out);
                }
                if let Some(r) = post_rest {
                    record(r, shadowed, out);
                }
            }
            MatchPattern::Hash { constant, pairs, rest } => {
                if let Some(c) = constant {
                    collect_expr(c, shadowed, out);
                }
                for (key, val) in pairs {
                    match val {
                        Some(p) => collect_match_pattern(p, shadowed, out),
                        None => record(key, shadowed, out),
                    }
                }
                if let Some(HashRest::Collect { name }) = rest {
                    record(name, shadowed, out);
                }
            }
        }
    }
    fn collect_expr(e: &Expr, shadowed: &HashSet<Symbol>, out: &mut HashSet<Symbol>) {
        match &*e.node {
            ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
                collect_lvalue(target, shadowed, out);
                collect_expr(value, shadowed, out);
            }
            ExprNode::MultiAssign { targets, value } => {
                for t in targets {
                    collect_lvalue(t, shadowed, out);
                }
                collect_expr(value, shadowed, out);
            }
            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                collect_expr(body, shadowed, out);
                for rc in rescues {
                    for c in &rc.classes {
                        collect_expr(c, shadowed, out);
                    }
                    if let Some(b) = &rc.binding {
                        record(b, shadowed, out);
                    }
                    collect_expr(&rc.body, shadowed, out);
                }
                if let Some(eb) = else_branch {
                    collect_expr(eb, shadowed, out);
                }
                if let Some(en) = ensure {
                    collect_expr(en, shadowed, out);
                }
            }
            ExprNode::Case { scrutinee, arms } => {
                collect_expr(scrutinee, shadowed, out);
                for arm in arms {
                    collect_pattern(&arm.pattern, shadowed, out);
                    if let Some(g) = &arm.guard {
                        collect_expr(g, shadowed, out);
                    }
                    collect_expr(&arm.body, shadowed, out);
                }
            }
            ExprNode::CaseMatch { scrutinee, arms, else_body } => {
                collect_expr(scrutinee, shadowed, out);
                for arm in arms {
                    collect_match_pattern(&arm.pattern, shadowed, out);
                    if let Some((_, g)) = &arm.guard {
                        collect_expr(g, shadowed, out);
                    }
                    collect_expr(&arm.body, shadowed, out);
                }
                if let Some(eb) = else_body {
                    collect_expr(eb, shadowed, out);
                }
            }
            ExprNode::MatchPredicate { value, pattern }
            | ExprNode::MatchRequired { value, pattern } => {
                collect_expr(value, shadowed, out);
                collect_match_pattern(pattern, shadowed, out);
            }
            ExprNode::Defined { operand } => {
                collect_expr(operand, shadowed, out);
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
                let mut inner_shadowed = shadowed.clone();
                for p in params {
                    inner_shadowed.insert(p.clone());
                }
                if let Some(r) = rest_param {
                    inner_shadowed.insert(r.clone());
                }
                for ep in extra_params {
                    if let Some(d) = &ep.default {
                        collect_expr(d, &inner_shadowed, out);
                    }
                    inner_shadowed.insert(ep.name.clone());
                }
                if let Some(bp) = block_param {
                    inner_shadowed.insert(bp.clone());
                }
                for bl in block_locals {
                    inner_shadowed.insert(bl.clone());
                }
                collect_expr(body, &inner_shadowed, out);
            }
            _ => {
                e.node.for_each_child(&mut |c| collect_expr(c, shadowed, out));
            }
        }
    }

    let mut locals = HashSet::default();
    if let Some(p) = param {
        locals.insert(p.clone());
    }
    collect_expr(body, &HashSet::default(), &mut locals);
    let mut renames = HashMap::default();
    for name in locals {
        let renamed = Symbol::from(format!("__uniqueness_{cond_idx}_{}", name.as_str()));
        renames.insert(name, renamed);
    }
    renames
}

/// Rewrite the body of `uniqueness: { conditions: -> { … } }` / `->(record) { … }`
/// so implicit-self calls and `self` run on `rel_var` (the uniqueness
/// `ActiveRecord::Relation`) while condition-local variables (including the
/// optional parameter) are renamed to fresh per-condition locals so multiple
/// conditions in `validate` never share local state, and self-rebinding blocks
/// (`instance_exec`, `instance_eval`, `class_eval`, `module_eval`, etc.)
/// preserve their nested receiver.
fn rewrite_uniqueness_conditions(
    body: &Expr,
    renames: &crate::det::HashMap<Symbol, Symbol>,
    rel_var: &Symbol,
) -> Expr {
    use crate::det::HashMap;
    use crate::expr::{HashRest, LValue, MatchPattern, Pattern};

    const KERNEL_HELPERS: &[&str] = &[
        "Array", "Complex", "Float", "Hash", "Integer", "Rational", "String",
        "format", "sprintf", "raise", "fail", "puts", "p", "print", "warn",
        "lambda", "proc", "rand", "sleep", "defined?",
    ];
    const SELF_REBINDING_METHODS: &[&str] = &[
        "instance_eval",
        "instance_exec",
        "class_eval",
        "class_exec",
        "module_eval",
        "module_exec",
        "define_method",
        "define_singleton_method",
    ];
    fn rename_sym(name: &mut Symbol, renames: &HashMap<Symbol, Symbol>) {
        if let Some(renamed) = renames.get(name) {
            *name = renamed.clone();
        }
    }
    fn walk_lvalue(
        lv: &mut LValue,
        renames: &HashMap<Symbol, Symbol>,
        rel_var: Option<&Symbol>,
    ) {
        match lv {
            LValue::Var { name, .. } => rename_sym(name, renames),
            LValue::Attr { recv, .. } => walk(recv, renames, rel_var),
            LValue::Index { recv, index } => {
                walk(recv, renames, rel_var);
                walk(index, renames, rel_var);
            }
            LValue::Ivar { .. } | LValue::Const { .. } => {}
        }
    }
    fn walk_pattern(
        pat: &mut Pattern,
        renames: &HashMap<Symbol, Symbol>,
        rel_var: Option<&Symbol>,
    ) {
        match pat {
            Pattern::Wildcard | Pattern::Lit { .. } => {}
            Pattern::Bind { name } => rename_sym(name, renames),
            Pattern::Array { elems, rest } => {
                for p in elems.iter_mut() {
                    walk_pattern(p, renames, rel_var);
                }
                if let Some(r) = rest {
                    rename_sym(r, renames);
                }
            }
            Pattern::Record { fields, .. } => {
                for (_, p) in fields.iter_mut() {
                    walk_pattern(p, renames, rel_var);
                }
            }
            Pattern::Expr { expr } => walk(expr, renames, rel_var),
        }
    }
    fn walk_match_pattern(
        pat: &mut MatchPattern,
        renames: &HashMap<Symbol, Symbol>,
        rel_var: Option<&Symbol>,
    ) {
        match pat {
            MatchPattern::Nil => {}
            MatchPattern::Value { expr } => walk(expr, renames, rel_var),
            MatchPattern::Bind { name } => rename_sym(name, renames),
            MatchPattern::Capture { pattern, name } => {
                walk_match_pattern(pattern, renames, rel_var);
                rename_sym(name, renames);
            }
            MatchPattern::Alt { alternatives } => {
                for a in alternatives.iter_mut() {
                    walk_match_pattern(a, renames, rel_var);
                }
            }
            MatchPattern::Array { constant, pre, rest, post } => {
                if let Some(c) = constant {
                    walk(c, renames, rel_var);
                }
                for p in pre.iter_mut().chain(post.iter_mut()) {
                    walk_match_pattern(p, renames, rel_var);
                }
                if let Some(Some(r)) = rest {
                    rename_sym(r, renames);
                }
            }
            MatchPattern::Find { constant, pre_rest, middle, post_rest } => {
                if let Some(c) = constant {
                    walk(c, renames, rel_var);
                }
                if let Some(r) = pre_rest {
                    rename_sym(r, renames);
                }
                for p in middle.iter_mut() {
                    walk_match_pattern(p, renames, rel_var);
                }
                if let Some(r) = post_rest {
                    rename_sym(r, renames);
                }
            }
            MatchPattern::Hash { constant, pairs, rest } => {
                if let Some(c) = constant {
                    walk(c, renames, rel_var);
                }
                for (key, val) in pairs.iter_mut() {
                    match val {
                        Some(p) => walk_match_pattern(p, renames, rel_var),
                        None => {
                            if let Some(renamed) = renames.get(key) {
                                *val = Some(MatchPattern::Bind { name: renamed.clone() });
                            }
                        }
                    }
                }
                if let Some(HashRest::Collect { name }) = rest {
                    rename_sym(name, renames);
                }
            }
        }
    }
    fn walk(e: &mut Expr, renames: &HashMap<Symbol, Symbol>, rel_var: Option<&Symbol>) {
        match &mut *e.node {
            ExprNode::SelfRef => {
                if let Some(rv) = rel_var {
                    *e = Expr::new(
                        e.span,
                        ExprNode::Var { id: crate::ident::VarId(0), name: rv.clone() },
                    );
                }
            }
            ExprNode::Var { name, .. } => rename_sym(name, renames),
            ExprNode::Assign { target, value } => {
                walk_lvalue(target, renames, rel_var);
                walk(value, renames, rel_var);
            }
            ExprNode::OpAssign { target, value, .. } => {
                walk_lvalue(target, renames, rel_var);
                walk(value, renames, rel_var);
            }
            ExprNode::MultiAssign { targets, value } => {
                for target in targets.iter_mut() {
                    walk_lvalue(target, renames, rel_var);
                }
                walk(value, renames, rel_var);
            }
            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                walk(body, renames, rel_var);
                for rc in rescues.iter_mut() {
                    for c in rc.classes.iter_mut() {
                        walk(c, renames, rel_var);
                    }
                    if let Some(b) = &mut rc.binding {
                        rename_sym(b, renames);
                    }
                    walk(&mut rc.body, renames, rel_var);
                }
                if let Some(eb) = else_branch {
                    walk(eb, renames, rel_var);
                }
                if let Some(en) = ensure {
                    walk(en, renames, rel_var);
                }
            }
            ExprNode::Case { scrutinee, arms } => {
                walk(scrutinee, renames, rel_var);
                for arm in arms.iter_mut() {
                    walk_pattern(&mut arm.pattern, renames, rel_var);
                    if let Some(g) = &mut arm.guard {
                        walk(g, renames, rel_var);
                    }
                    walk(&mut arm.body, renames, rel_var);
                }
            }
            ExprNode::CaseMatch { scrutinee, arms, else_body } => {
                walk(scrutinee, renames, rel_var);
                for arm in arms.iter_mut() {
                    walk_match_pattern(&mut arm.pattern, renames, rel_var);
                    if let Some((_, g)) = &mut arm.guard {
                        walk(g, renames, rel_var);
                    }
                    walk(&mut arm.body, renames, rel_var);
                }
                if let Some(eb) = else_body {
                    walk(eb, renames, rel_var);
                }
            }
            ExprNode::MatchPredicate { value, pattern }
            | ExprNode::MatchRequired { value, pattern } => {
                walk(value, renames, rel_var);
                walk_match_pattern(pattern, renames, rel_var);
            }
            ExprNode::Defined { operand } => {
                walk(operand, renames, rel_var);
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                if let Some(r) = recv {
                    walk(r, renames, rel_var);
                }
                for a in args.iter_mut() {
                    walk(a, renames, rel_var);
                }
                if let Some(b) = block {
                    if SELF_REBINDING_METHODS.contains(&method.as_str())
                        && matches!(&*b.node, ExprNode::Lambda { .. })
                    {
                        walk(b, renames, None);
                    } else {
                        walk(b, renames, rel_var);
                    }
                }
                if recv.is_none()
                    && !KERNEL_HELPERS.contains(&method.as_str())
                    && let Some(rv) = rel_var
                {
                    *recv = Some(Expr::new(
                        e.span,
                        ExprNode::Var { id: crate::ident::VarId(0), name: rv.clone() },
                    ));
                }
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
                let mut inner_renames = renames.clone();
                for p in params {
                    inner_renames.remove(p);
                }
                if let Some(r) = rest_param {
                    inner_renames.remove(r);
                }
                for ep in extra_params.iter_mut() {
                    if let Some(d) = &mut ep.default {
                        walk(d, &inner_renames, rel_var);
                    }
                    inner_renames.remove(&ep.name);
                }
                if let Some(bp) = block_param {
                    inner_renames.remove(bp);
                }
                for bl in block_locals {
                    inner_renames.remove(bl);
                }
                walk(body, &inner_renames, rel_var);
            }
            _ => {
                e.node.for_each_child_mut(&mut |c| walk(c, renames, rel_var));
            }
        }
    }
    let mut out = body.clone();
    walk(&mut out, renames, Some(rel_var));
    out
}

/// `check`, or `importing` while activerecord-import validates the record (`runtime/gems/activerecord_import/activerecord_import.rb`): the
/// gem swaps an association's presence for its key's, and drops uniqueness.
fn while_importing(asks: &str, importing: Expr, check: Expr) -> Expr {
    let cond = crate::lower::typing::with_ty(self_call(Symbol::from(asks)), Ty::Bool);
    Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: importing, else_branch: check })
}

fn nil() -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
}

/// The key slot holds none: nil, or the 0 a NOT NULL one starts from. Not the 0 of a nullable key, which was assigned.
fn unset_key(key: &Symbol, table: Option<&crate::schema::Table>) -> Expr {
    let column = table.and_then(|t| t.columns.iter().find(|c| c.name == *key));
    let held = column.filter(|c| c.unset_until_assigned).map(super::schema::col_storage_name);
    match held {
        // Not after the nullable arm: a held key counts as nullable, and Spinel's reader answers its 0.
        Some(storage) => send(ivar(&storage), "nil?", vec![]),
        // Rails' presence of the key: a blank String is none.
        None if column.is_some_and(|c| matches!(super::ty_of_column(&c.col_type), Ty::Str)) => {
            let stripped = send(send(ivar(key), "to_s", vec![]), "strip", vec![]);
            bool_op(BoolOpKind::Or, send(ivar(key), "nil?", vec![]), send(stripped, "empty?", vec![]))
        }
        None if column.is_some_and(|c| c.nullable) => send(ivar(key), "nil?", vec![]),
        None => {
            let zero = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: 0 } });
            bool_op(BoolOpKind::Or, send(ivar(key), "nil?", vec![]), send(ivar(key), "==", vec![zero]))
        }
    }
}

/// What a required `belongs_to`'s presence check can read.
enum PresenceSource {
    /// The key column's unset state, then the association reader.
    KeyAndReader,
    /// The reader alone, where the writer keeps the record it is given
    /// (the Ruby family): an unsaved one has no key yet, and the reader
    /// already answers nil for an unset key.
    ReaderOnly,
    /// The reader, for a polymorphic association: its writer keeps an
    /// unsaved record under the runtime's 0 key, so the key cannot decide
    /// whether the record is there — the reader can, because it holds
    /// what the writer was given. The reader finds only the `classes` it
    /// dispatches on, so a set key whose `type_column` names any other
    /// class passes, as the key alone decided before; Rails loads that
    /// class's row.
    Reader { type_column: Symbol, classes: Vec<String> },
    /// The key column alone. A polymorphic association whose implementors
    /// never resolved has no synthesized reader to call (`Record.find_by`
    /// would name a phantom class), so its key pair is all there is.
    Key,
}

/// `if @fk.nil? || @fk == 0 || <assoc>.nil?` — a required `belongs_to`'s
/// presence check, `"<Assoc> must exist"` (type `:blank`, as Rails adds
/// it for `message: :required`); `if <assoc>.nil?` alone where the writer
/// keeps the record (`PresenceSource::ReaderOnly`). The reader is what
/// Rails validates, so assigning the record itself makes the check pass
/// before either side is saved, and a key pair naming no row makes it fail. For a polymorphic
/// association the reader is also what picks the class — from the row's
/// `<assoc>_type` column — so the check never names one.
fn inline_belongs_to_check(
    msgs: Messages,
    assoc_name: &Symbol,
    foreign_key: &Symbol,
    nil_slot: Option<&Symbol>,
    source: PresenceSource,
) -> Expr {
    let fk_ivar = ivar(foreign_key);
    // `@fk.nil?`
    let nil_check = send(fk_ivar.clone(), "nil?", vec![]);
    // `@fk == 0`
    let zero_check = send(
        fk_ivar,
        "==",
        vec![Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Int { value: 0 } },
        )],
    );
    // Not a `:required` error: Rails' `belongs_to` validates presence with `message: :required`, so the type stays `:blank`.
    let mut message = msgs.error(assoc_name.as_str(), "required", &Default::default());
    message.kind = "blank".to_string();
    let push_err = errors_push(assoc_name.as_str(), message);
    // Held and nullable integer slots both distinguish nil from zero.
    let unset = match nil_slot {
        Some(storage) => send(ivar(storage), "nil?", vec![]),
        None => bool_op(BoolOpKind::Or, nil_check, zero_check),
    };
    if matches!(source, PresenceSource::Key) {
        return if_with_nil_else(unset, push_err);
    }
    // `<assoc>.nil?` — the association reader, on self.
    let reader = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: None,
            method: assoc_name.clone(),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let missing = send(reader, "nil?", vec![]);
    let cond = match source {
        PresenceSource::KeyAndReader => bool_op(BoolOpKind::Or, unset, missing),
        PresenceSource::ReaderOnly => missing,
        // `<assoc>.nil? && (<unset> || @<type>.nil? || [<classes>].include?(@<type>))`
        PresenceSource::Reader { type_column, classes } => {
            let names = Expr::new(
                Span::synthetic(),
                ExprNode::Array {
                    elements: classes
                        .into_iter()
                        .map(|value| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value } }))
                        .collect(),
                    style: crate::expr::ArrayStyle::Brackets,
                },
            );
            let untyped = send(ivar(&type_column), "nil?", vec![]);
            let known = send(names, "include?", vec![ivar(&type_column)]);
            let checked = bool_op(BoolOpKind::Or, bool_op(BoolOpKind::Or, unset, untyped), known);
            bool_op(BoolOpKind::And, missing, checked)
        }
        PresenceSource::Key => unreachable!("answered above"),
    };
    if_with_nil_else(cond, push_err)
}

fn self_call(method: Symbol) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Send { recv: None, method, args: vec![], block: None, parenthesized: false })
}

/// The presence check, failing as well when an autosaved target is marked for destruction: Rails reads it as absent.
fn fail_when_marked(check: Expr, marked: Symbol) -> Expr {
    let ExprNode::If { cond, then_branch, else_branch } = &*check.node else { return check };
    Expr::new(
        check.span,
        ExprNode::If {
            cond: bool_op(BoolOpKind::Or, cond.clone(), self_call(marked)),
            then_branch: then_branch.clone(),
            else_branch: else_branch.clone(),
        },
    )
}

/// `if <cond> … end` from `inline_belongs_to_check`, with `&&
/// (@__nested_<assoc>.nil? || @__nested_<assoc>.empty?)` added: no record
/// built or updated by the association's nested-attributes writer is
/// waiting for the save. A record the writer marked for destruction
/// counts as absent, as Rails' presence check reads it: the check also
/// fails when the generated `__nested_<assoc>_marked` answers true,
/// whatever changes are waiting for it.
fn skip_when_nested_pending(check: Expr, assoc_name: &Symbol) -> Expr {
    let ExprNode::If { cond, then_branch, else_branch } = &*check.node else { return check };
    let pending = ivar(&Symbol::from(format!("__nested_{}", assoc_name.as_str())));
    let none_pending = bool_op(
        BoolOpKind::Or,
        send(pending.clone(), "nil?", vec![]),
        send(pending, "empty?", vec![]),
    );
    let marked = self_call(Symbol::from(format!("__nested_{}_marked", assoc_name.as_str())));
    let missing = bool_op(BoolOpKind::And, cond.clone(), none_pending);
    Expr::new(
        check.span,
        ExprNode::If {
            cond: bool_op(BoolOpKind::Or, missing, marked),
            then_branch: then_branch.clone(),
            else_branch: else_branch.clone(),
        },
    )
}

/// `validate :method, if: :pred` / `unless: :pred`. The Symbol becomes
/// the same receiverless call `validates`'s expression guard uses.
fn with_method_guard(body: Expr, if_method: &Option<Symbol>, unless_method: &Option<Symbol>) -> Expr {
    let bare = |m: &Symbol| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: m.clone(),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        )
    };
    with_condition_guard(body, &if_method.as_ref().map(bare), &unless_method.as_ref().map(bare))
}

/// `if:` / `unless:` on `validates`. Both given: the check runs only
/// when `if:` holds and `unless:` does not — the `unless` guard nests
/// inside the `if`.
fn with_condition_guard(body: Expr, if_cond: &Option<Expr>, unless_cond: &Option<Expr>) -> Expr {
    let nil = || Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
    let if_expr = if_cond.clone();
    let unless_expr = unless_cond.clone();
    let guarded = match unless_expr {
        Some(cond) => Expr::new(
            Span::synthetic(),
            ExprNode::If { cond, then_branch: nil(), else_branch: body },
        ),
        None => body,
    };
    match if_expr {
        Some(cond) => Expr::new(
            Span::synthetic(),
            ExprNode::If { cond, then_branch: guarded, else_branch: nil() },
        ),
        None => guarded,
    }
}

/// `@<attr>` — direct ivar read passed as the `value` positional arg
/// to every validates_* helper.
/// The model's own file declares `attr` by `attr_accessor` / `attr_reader`, whose reader is the ivar itself.
fn own_ivar_accessor(model: &Model, attr: &Symbol) -> bool {
    model.body.iter().any(|item| matches!(item, crate::dialect::ModelBodyItem::Unknown { expr, .. }
        if expr.span.file == model.span.file
            && matches!(&*expr.node, ExprNode::Send { recv: None, method, args, .. }
                if matches!(method.as_str(), "attr_accessor" | "attr_reader")
                    && args.iter().any(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { value } } if value == attr)))))
}

fn read_through_reader(expr: &mut Expr, attr: &Symbol) {
    expr.node.for_each_child_mut(&mut |c| read_through_reader(c, attr));
    if matches!(&*expr.node, ExprNode::Ivar { name } if name == attr) {
        *expr.node = ExprNode::Send { recv: None, method: attr.clone(), args: vec![], block: None, parenthesized: false };
    }
}

/// The number Rails' validator parses, `ActiveSupport.numericality_number(nil, @attr)`, for each `@attr` of a
/// `numericality:` check, not of the `allow_nil:` / `allow_blank:` skip around it: an attribute no column holds (an
/// hstore's accessor) answers a String.
fn read_parsed_number(expr: &mut Expr, attr: &Symbol) {
    if let ExprNode::If { then_branch, else_branch, .. } = &mut *expr.node
        && matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Nil })
    {
        return read_parsed_number(else_branch, attr);
    }
    whole_bound(expr, attr);
    expr.node.for_each_child_mut(&mut |c| read_parsed_number(c, attr));
    if matches!(&*expr.node, ExprNode::Ivar { name } if name == attr) {
        let support = class_const(&ClassId(Symbol::from("ActiveSupport")));
        *expr = send(support, "numericality_number", vec![nil(), ivar(attr)]);
    }
}

/// A whole bound `@attr` is compared with is an Integer again (`1`, not `1.0`), for the parsed number that takes the
/// place of `@attr`: a Rational is compared with it exactly.
pub(crate) fn whole_bound(expr: &mut Expr, attr: &Symbol) {
    if let ExprNode::Send { recv: Some(recv), method, args, .. } = &mut *expr.node
        && matches!(&*recv.node, ExprNode::Ivar { name } if name == attr)
        && matches!(method.as_str(), "<" | "<=" | ">" | ">=" | "==" | "!=")
        && let [bound] = args.as_mut_slice()
        && let ExprNode::Lit { value } = &mut *bound.node
        && let Literal::Float { value: float } = value
        && *float == float.trunc()
        && float.abs() < 9_007_199_254_740_992.0
    {
        *value = Literal::Int { value: *float as i64 };
        bound.ty = Some(Ty::Int);
    }
}

fn rename_ivar(expr: &mut Expr, from: &Symbol, to: &Symbol) {
    expr.node.for_each_child_mut(&mut |c| rename_ivar(c, from, to));
    if let ExprNode::Ivar { name } = &mut *expr.node
        && name == from
    {
        *name = to.clone();
    }
}

fn ivar(attr: &Symbol) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Ivar { name: attr.clone() })
}

/// Inline `validates :attr, presence: true` expansion.
/// Generates the IR equivalent of:
///   if @attr.nil? || (@attr.is_a?(String) && @attr.empty?) || (@attr.is_a?(Array) && @attr.empty?)
///     errors << "attr can't be blank"
///   end
///
/// Mirrors `runtime/ruby/active_record/validations.rb::validates_presence_of`
/// exactly; no behavior change vs. the helper-call form, but the
/// expansion lives in the IR so every target emits inline checks
/// instead of routing through the Validations module at runtime.
/// When `attr_ty` is `Some(Ty::Str)` the `is_a?(Array)` arm drops out
/// (typed targets like TS narrow `Array.isArray(stringField)` to
/// `never` and reject the subsequent property access). Same logic for
/// `Some(Ty::Array { .. })` — the String arm drops. `None` keeps the
/// generic three-way form so untyped/dynamic-shape attrs still work.
fn inline_presence_check(msgs: Messages, attr: &Symbol, attr_ty: Option<&Ty>, runtime_relation: super::RuntimeRelation) -> Expr {
    let cond = blank_cond(attr, attr_ty, runtime_relation);
    // `errors << "attr can't be blank"`
    let push_err = errors_push(attr.as_str(), msgs.error(attr.as_str(), "blank", &Default::default()));
    // The wrapping `if cond then push_err end` (Nil else).
    if_with_nil_else(cond, push_err)
}

/// Rails' `blank?` for a presence or absence check: nil, `false`, a String
/// of nothing but Unicode whitespace (`/\A[[:space:]]*\z/`: U+3000 and
/// U+00A0 count, U+200B does not), an empty Array or Hash.
///
/// The ruby family can hold the raw input in any column (the writer does not
/// cast), so every column but a String, Array or temporal one gets the full
/// test, and a String column the whitespace regex over its value's `to_s`
/// (Rails casts a non-String value there first, and no cast is blank). A strict target's field is
/// its column's type, so it gets only what that type can be: a String's
/// `strip.empty?` (each target's trim: Unicode White_Space on rust and go;
/// TypeScript's `trim()` keeps U+0085 and removes U+FEFF, the two places
/// it differs from Rails' `blank?`),
/// a boolean's `== false`, an Array's `empty?`, and `nil?` alone for a
/// number. No `empty?` on a type that has none.
///
/// Temporal columns (a `Time`, `Date` or `ActiveSupport::Duration`
/// attribute, nullable or not) store their text in `@<attr>_raw`;
/// `@<attr>` is never the storage slot (the ruby tree's parse memo is
/// `@__t_<attr>`), so a check against it fired unconditionally —
/// lobsters' `validates :created_at, presence: true` on Username
/// rejected every record. Blank on the stored form is nil-or-empty text.
fn blank_cond(attr: &Symbol, attr_ty: Option<&Ty>, runtime_relation: super::RuntimeRelation) -> Expr {
    let temporal = match peel_nilable(attr_ty).0 {
        Some(Ty::Time | Ty::Date) => true,
        Some(Ty::Class { id, .. }) => id.0.as_str() == "ActiveSupport::Duration",
        _ => false,
    };
    if temporal {
        let raw_ivar = ivar(&Symbol::from(format!("{}_raw", attr.as_str())));
        return bool_op(
            BoolOpKind::Or,
            send(raw_ivar.clone(), "nil?", vec![]),
            send(raw_ivar, "empty?", vec![]),
        );
    }
    let attr_ivar = ivar(attr);
    let nil_check = send(attr_ivar.clone(), "nil?", vec![]);
    // Nullable column: the `nil?` disjunct already covers nil, so the
    // emptiness test reads the narrowed value — `@attr.empty?` on an
    // Option doesn't compile on a strict target.
    let (attr_ty, nilable) = peel_nilable(attr_ty);
    let narrowed = match (nilable, attr_ty) {
        (true, Some(inner)) => narrowed_ivar(attr, inner),
        _ => attr_ivar.clone(),
    };
    let or = |a, b| bool_op(BoolOpKind::Or, a, b);
    let and = |a, b| bool_op(BoolOpKind::And, a, b);
    let is_false = |value: Expr| {
        send(value, "==", vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } })])
    };
    match (runtime_relation, attr_ty) {
        (_, Some(Ty::Array { .. })) => or(nil_check, send(narrowed, "empty?", vec![])),
        // The uncast writer can hold an Integer, `false` or an Array here,
        // which Rails casts to a String before validating (`5` is `"5"`,
        // `false` is `"f"`, `[]` is `"[]"`): none is blank, and `to_s`
        // answers the same without raising on the regexp.
        (super::RuntimeRelation::Present, Some(Ty::Str)) => {
            or(nil_check, whitespace(send(attr_ivar.clone(), "to_s", vec![])))
        }
        (super::RuntimeRelation::Present, _) => or(
            or(
                or(or(nil_check, is_false(attr_ivar.clone())), and(is_a_check(&attr_ivar, "String"), whitespace(attr_ivar.clone()))),
                and(is_a_check(&attr_ivar, "Array"), send(attr_ivar.clone(), "empty?", vec![])),
            ),
            and(is_a_check(&attr_ivar, "Hash"), send(attr_ivar, "empty?", vec![])),
        ),
        (super::RuntimeRelation::Absent, Some(Ty::Str)) => {
            or(nil_check, send(stripped_str(narrowed), "empty?", vec![]))
        }
        (super::RuntimeRelation::Absent, Some(Ty::Bool)) => or(nil_check, is_false(narrowed)),
        (super::RuntimeRelation::Absent, Some(_)) => nil_check,
        // No type known: the old generic form, unchanged.
        (super::RuntimeRelation::Absent, None) => or(
            or(nil_check, and(is_a_check(&attr_ivar, "String"), send(attr_ivar.clone(), "empty?", vec![]))),
            and(is_a_check(&attr_ivar, "Array"), send(attr_ivar, "empty?", vec![])),
        ),
    }
}

/// Rails' `blank?` for a String, `/\A[[:space:]]*\z/.match?(value)`:
/// U+3000 and U+00A0 count as whitespace, U+200B does not.
pub(super) fn whitespace(value: Expr) -> Expr {
    let re = Expr::new(
        Span::synthetic(),
        ExprNode::Lit { value: Literal::Regex { pattern: r"\A[[:space:]]*\z".to_string(), flags: String::new() } },
    );
    send(re, "match?", vec![value])
}

/// Rails skips an `EachValidator` for a nil value under `allow_nil:` and a
/// blank one under `allow_blank:` (`EachValidator#validate`): the checks
/// run in the `else` of `if <skip> then nil`.
fn skip_nil_or_blank(
    checks: Vec<Expr>,
    attr: &Symbol,
    attr_ty: Option<&Ty>,
    allow_nil: Option<bool>,
    allow_blank: Option<bool>,
    runtime_relation: super::RuntimeRelation,
) -> Vec<Expr> {
    let cond = if allow_blank == Some(true) {
        allow_blank_cond(attr, attr_ty, runtime_relation)
    } else if allow_nil == Some(true) {
        send(ivar(attr), "nil?", vec![])
    } else {
        return checks;
    };
    vec![Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond,
            then_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            else_branch: seq(checks),
        },
    )]
}

/// `allow_blank:`'s skip for a numericality or format rule. On the ruby
/// family the uncast writer can store the raw input, so a whitespace-only
/// String (and `false`) is blank, as Rails reads it: `@attr.nil? ||
/// @attr == false || /\A[[:space:]]*\z/.match?(@attr.to_s)` (`to_s`, the
/// spelling Spinel takes; the presence check's whitespace test). A String column drops the `false` disjunct: Rails casts `false`
/// to `"f"` there, which is not blank. A strict target's field is its
/// column's type: a String's narrowed `strip.empty?`, a Boolean's
/// narrowed `== false` (`false.blank?` is true), else `nil?` (a numeric
/// field is never a String or `false`), which every target compiles.
/// Narrower than the presence check's test, which is unchanged, and which stands here too on the ruby family where the
/// value may be an Array or a Hash ([`may_hold_collection`]): an empty one is blank.
fn allow_blank_cond(attr: &Symbol, attr_ty: Option<&Ty>, runtime_relation: super::RuntimeRelation) -> Expr {
    if runtime_relation == super::RuntimeRelation::Present && may_hold_collection(attr_ty) {
        return blank_cond(attr, attr_ty, runtime_relation);
    }
    let value = ivar(attr);
    let nil = send(value.clone(), "nil?", vec![]);
    let (attr_ty, nilable) = peel_nilable(attr_ty);
    let string_column = matches!(attr_ty, Some(Ty::Str));
    match runtime_relation {
        super::RuntimeRelation::Present => {
            let empty = whitespace(send(value.clone(), "to_s", vec![]));
            if string_column {
                return bool_op(BoolOpKind::Or, nil, empty);
            }
            let falsy = send(
                value,
                "==",
                vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } })],
            );
            bool_op(BoolOpKind::Or, bool_op(BoolOpKind::Or, nil, falsy), empty)
        }
        super::RuntimeRelation::Absent if string_column => {
            // The `nil?` disjunct covers nil, so the strip reads the
            // narrowed value, as the presence check's does.
            let narrowed = if nilable { narrowed_ivar(attr, &Ty::Str) } else { value };
            bool_op(BoolOpKind::Or, nil, send(stripped_str(narrowed), "empty?", vec![]))
        }
        super::RuntimeRelation::Absent if matches!(attr_ty, Some(Ty::Bool)) => {
            let narrowed = if nilable { narrowed_ivar(attr, &Ty::Bool) } else { value };
            let falsy = send(
                narrowed,
                "==",
                vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } })],
            );
            bool_op(BoolOpKind::Or, nil, falsy)
        }
        super::RuntimeRelation::Absent => nil,
    }
}

/// Whether a value of the type may be an Array or a Hash: a JSON-held column's is untyped, and an attribute no column
/// holds has no type.
fn may_hold_collection(attr_ty: Option<&Ty>) -> bool {
    matches!(peel_nilable(attr_ty).0, None | Some(Ty::Untyped | Ty::Array { .. } | Ty::Hash { .. }))
}

/// Inline `validates :attr, absence: true` — the negation of presence.
///   if !(@attr.nil? || (@attr.is_a?(String) && @attr.empty?) || (@attr.is_a?(Array) && @attr.empty?))
///     errors << "attr must be blank"
///   end
/// Reuses the presence condition tree and wraps with unary `!`.
fn inline_absence_check(msgs: Messages, attr: &Symbol, attr_ty: Option<&Ty>, runtime_relation: super::RuntimeRelation) -> Expr {
    let not_blank = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(blank_cond(attr, attr_ty, runtime_relation)),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let push_err = errors_push(attr.as_str(), msgs.error(attr.as_str(), "present", &Default::default()));
    if_with_nil_else(not_blank, push_err)
}

/// Inline `validates :attr, inclusion: { in: [v1, v2, …] }`.
///   if ![v1, v2, …].include?(@attr)
///     errors << "attr is not included in the list"
///   end
/// The `within.nil?` guard from the runtime helper is unnecessary —
/// the list is a known literal at lower time.
fn inline_inclusion_check(
    msgs: Messages,
    attr: &Symbol,
    values: &[Literal],
    range: Option<&crate::dialect::InclusionRange>,
) -> Expr {
    if let Some(range) = range {
        // `nil` is not in the range. Numeric `Range#include?` is
        // `cover?`: `1..3` accepts `1.5`, and `1...3` rejects `3`.
        let attr_ivar = ivar(attr);
        let begin = Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Float { value: range.begin } },
        );
        let end = Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Float { value: range.end } },
        );
        let below = send(attr_ivar.clone(), "<", vec![begin]);
        let above_op = if range.exclusive { ">=" } else { ">" };
        let above = send(attr_ivar.clone(), above_op, vec![end]);
        let outside = bool_op(BoolOpKind::Or, below, above);
        // A non-numeric value makes `<` raise. `cover?` is false when
        // `<=>` is nil, and Rails records the inclusion error.
        let nil = send(attr_ivar.clone(), "nil?", vec![]);
        let not_numeric = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(is_a_check(&attr_ivar, "Numeric")),
                method: Symbol::from("!"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let push_err =
            errors_push(attr.as_str(), msgs.error(attr.as_str(), "inclusion", &Default::default()));
        let bad = bool_op(BoolOpKind::Or, nil, not_numeric);
        return if_with_nil_else(bool_op(BoolOpKind::Or, bad, outside), push_err);
    }
    let array_lit = Expr::new(
        Span::synthetic(),
        ExprNode::Array {
            elements: values
                .iter()
                .map(|lit| Expr::new(Span::synthetic(), ExprNode::Lit { value: lit.clone() }))
                .collect(),
            style: ArrayStyle::Brackets,
        },
    );
    let attr_ivar = ivar(attr);
    let include_call = send(array_lit, "include?", vec![attr_ivar]);
    let not_included = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(include_call),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let push_err =
        errors_push(attr.as_str(), msgs.error(attr.as_str(), "inclusion", &Default::default()));
    if_with_nil_else(not_included, push_err)
}

/// What an enum column stores for each label in `values`. The reader Rails validates through answers a String label or
/// nil, so any other element (a Symbol, a name the enum lacks) matches no record and is left out. So is a label whose
/// stored value an unlisted label shares, which `enum_alias_gaps_for_target` reports. A list left empty is kept as
/// written, and its labels match no stored value.
fn stored_for_labels(values: &[Literal], mapping: &[(String, Literal)]) -> Vec<Literal> {
    let stored: Vec<Literal> = values
        .iter()
        .filter_map(|value| match value {
            Literal::Str { value } if !crate::lower::validations::shares_value_with_unlisted(value, values, mapping) => mapping.iter().find(|(label, _)| label == value).map(|(_, stored)| stored.clone()),
            Literal::Nil => Some(Literal::Nil),
            _ => None,
        })
        .collect();
    if stored.is_empty() { values.to_vec() } else { stored }
}

/// Inline `inclusion:` / `exclusion:` with a callable `in:`, the set read
/// on the record when it validates (Rails' `Clusivity#include?`):
///   if !(<set>).include?(@attr)      # inclusion: "is not included in the list"
///   if (<set>).include?(@attr)       # exclusion: "is reserved"
///     errors << …
///   end
///
/// An Array value (an array column the target stores as an Array) is in
/// the set when every element is, as `Clusivity#include?` checks it:
/// `@attr.all? { |v| (<set>).include?(v) }` (nil is asked of the set as
/// it is). So an exclusion rejects it
/// only when all of its elements are reserved, and `[]` is in every set.
/// The set is read once per element there, where Rails reads it once.
fn inline_set_call_check(msgs: Messages, attr: &Symbol, set: &Expr, exclusion: bool, attr_ty: Option<&Ty>) -> Expr {
    let include_call = if is_array_ty(attr_ty) {
        let elem = Symbol::from("v");
        let test = send(
            set.clone(),
            "include?",
            vec![Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: elem.clone() })],
        );
        let block = Expr::new(
            Span::synthetic(),
            ExprNode::Lambda {
                extra_params: Vec::new(),
                rest_param: None,
                params: vec![elem],
                block_param: None,
                block_locals: Vec::new(),
                body: test,
                block_style: crate::expr::BlockStyle::Brace,
            },
        );
        let all = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(ivar(attr)), method: Symbol::from("all?"), args: vec![], block: Some(block), parenthesized: false },
        );
        // A nil column value isn't an Array: Rails asks the set for nil.
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: send(ivar(attr), "nil?", vec![]),
                then_branch: send(set.clone(), "include?", vec![ivar(attr)]),
                else_branch: all,
            },
        )
    } else {
        send(set.clone(), "include?", vec![ivar(attr)])
    };
    let cond = if exclusion {
        include_call
    } else {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(include_call),
                method: Symbol::from("!"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };
    let kind = if exclusion { "exclusion" } else { "inclusion" };
    let push_err = errors_push(attr.as_str(), msgs.error(attr.as_str(), kind, &Default::default()));
    if_with_nil_else(cond, push_err)
}

/// Rails' `ComparisonValidator#validate_each`: a nil or blank value is `:blank` (once, as its loop returns there);
/// otherwise each bound is read on the record and the value compared with it, an error of the option's kind whose
/// `%{count}` is the bound as I18n interpolates it (`to_s`).
fn inline_comparison_check(msgs: Messages, attr: &Symbol, checks: &[(Symbol, Expr)]) -> Expr {
    const RAISED: &str = "\u{1}comparison-raised\u{1}";
    let var = |name: &str| Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(name) });
    let assign = |name: &str, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from(name) }, value })
    };
    // Read once, before any bound, as Rails reads it: the reader, not the ivar (a date or time column keeps its raw
    // text there).
    let reader = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: None, method: attr.clone(), args: vec![], block: None, parenthesized: false },
    );
    let value = || var("__comparison_value");
    // `ActiveSupport.blank?`, not `blank?` on the value: Spinel's Date answers no `blank?`.
    let support = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] });
    let blank = bool_op(BoolOpKind::Or, send(value(), "nil?", vec![]), send(support, "blank?", vec![value()]));
    let mut stmts = Vec::new();
    for (i, (option, bound)) in checks.iter().enumerate() {
        let name = format!("__comparison_bound_{i}");
        let op = match option.as_str() {
            "greater_than" => ">",
            "greater_than_or_equal_to" => ">=",
            "equal_to" => "==",
            "less_than" => "<",
            "less_than_or_equal_to" => "<=",
            _ => "!=",
        };
        let holds = send(value(), op, vec![var(&name)]);
        let fails = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(holds), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false },
        );
        let build_comparison_error = |err_kind: &str| -> Expr {
            // Not a Float: `format_float` drops the `.0` that Ruby's `to_s` keeps in the message.
            let literal_count = match &*bound.node {
                ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
                _ => None,
            };
            if let Some(lit) = literal_count {
                let msg = msgs.error(attr.as_str(), err_kind, &ErrorOpts::count(lit));
                return errors_push(attr.as_str(), msg);
            }
            read_bound_error(msgs, attr, err_kind, &var(&name))
        };
        let compare = if_with_nil_else(fails, build_comparison_error(option.as_str()));
        // Rails resolves the first bound before it asks whether the value is blank, and a blank value ends the
        // checks there with `:blank` (`validate_each` returns), so only the first check asks.
        let decided = if i == 0 {
            let blank_err = build_comparison_error("blank");
            Expr::new(Span::synthetic(), ExprNode::If { cond: blank.clone(), then_branch: blank_err, else_branch: compare })
        } else {
            compare
        };
        let check = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![assign(&name, bound.clone()), decided] });
        // Rails rescues an ArgumentError of each check (`5 > nil`) into an error of its message, and goes on.
        let mut raised = msgs.error(attr.as_str(), option.as_str(), &ErrorOpts { message: Some(RAISED.to_string()), ..Default::default() });
        let message = send(var("__comparison_error"), "message", vec![]);
        fill_count(&mut raised.full, RAISED, &message);
        fill_count(&mut raised.bare, RAISED, &message);
        let argument_error = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ArgumentError")] });
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::BeginRescue {
                body: check,
                rescues: vec![crate::expr::RescueClause {
                    classes: vec![argument_error],
                    binding: Some(Symbol::from("__comparison_error")),
                    body: errors_push(attr.as_str(), raised),
                }],
                else_branch: None,
                ensure: None,
                implicit: false,
            },
        ));
    }
    let mut exprs = vec![assign("__comparison_value", reader)];
    let mut rest = stmts.into_iter();
    exprs.extend(rest.next());
    let later: Vec<Expr> = rest.collect();
    if !later.is_empty() {
        let not_blank = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(blank), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false },
        );
        exprs.push(if_with_nil_else(not_blank, Expr::new(Span::synthetic(), ExprNode::Seq { exprs: later })));
    }
    Expr::new(Span::synthetic(), ExprNode::Seq { exprs })
}

/// The error of `kind` whose `%{count}` is a bound known as the record validates, as I18n interpolates it (`to_s`).
fn read_bound_error(msgs: Messages, attr: &Symbol, kind: &str, bound: &Expr) -> Expr {
    const COUNT: &str = "\u{1}bound-count\u{1}";
    let count = send(bound.clone(), "to_s", vec![]);
    let mut other_msg = msgs.error(attr.as_str(), kind, &ErrorOpts::count(COUNT));
    fill_count(&mut other_msg.full, COUNT, &count);
    fill_count(&mut other_msg.bare, COUNT, &count);
    // If the locale defines distinct `.one` vs `.other` forms (e.g. via a Symbol `message:` key),
    // branch on `bound == 1` so dynamic bounds select the matching plural template at runtime.
    let one_msg = msgs.error(attr.as_str(), kind, &ErrorOpts::count(1));
    let mut other_as_one = msgs.error(attr.as_str(), kind, &ErrorOpts::count(COUNT)).bare;
    write_count(&mut other_as_one, COUNT, "1");
    if one_msg.bare == other_as_one {
        return errors_push(attr.as_str(), other_msg);
    }
    let one = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: 1 } });
    Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(bound.clone(), "==", vec![one]),
            then_branch: errors_push(attr.as_str(), one_msg),
            else_branch: errors_push(attr.as_str(), other_msg),
        },
    )
}

fn write_count(e: &mut Expr, marker: &str, count: &str) {
    match &mut *e.node {
        ExprNode::Lit { value: Literal::Str { value } } => *value = value.replace(marker, count),
        ExprNode::StringInterp { parts } => parts.iter_mut().for_each(|part| match part {
            crate::expr::InterpPart::Text { value } => *value = value.replace(marker, count),
            crate::expr::InterpPart::Expr { .. } => {}
        }),
        _ => e.node.for_each_child_mut(&mut |c| write_count(c, marker, count)),
    }
}

/// A message built with `marker` for its `%{count}`, the marker read as `count` where it stands.
fn fill_count(e: &mut Expr, marker: &str, count: &Expr) {
    let split = |text: &str| -> Option<Vec<crate::expr::InterpPart>> {
        if !text.contains(marker) {
            return None;
        }
        let mut parts = Vec::new();
        for (i, piece) in text.split(marker).enumerate() {
            if i > 0 {
                parts.push(crate::expr::InterpPart::Expr { expr: count.clone() });
            }
            if !piece.is_empty() {
                parts.push(crate::expr::InterpPart::Text { value: piece.to_string() });
            }
        }
        Some(parts)
    };
    match &mut *e.node {
        ExprNode::Lit { value: Literal::Str { value } } => {
            if let Some(parts) = split(value) {
                *e = Expr::new(e.span, ExprNode::StringInterp { parts });
            }
        }
        ExprNode::StringInterp { parts } => {
            let mut out = Vec::new();
            for part in std::mem::take(parts) {
                match part {
                    crate::expr::InterpPart::Text { value } => match split(&value) {
                        Some(pieces) => out.extend(pieces),
                        None => out.push(crate::expr::InterpPart::Text { value }),
                    },
                    other => out.push(other),
                }
            }
            *parts = out;
        }
        _ => e.node.for_each_child_mut(&mut |c| fill_count(c, marker, count)),
    }
}

/// An Array slot, nullable or not (`ty_of_column_slot`'s stored array
/// column, `Array[T] | nil` when the column allows null).
fn is_array_ty(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Array { .. }) => true,
        Some(Ty::Union { variants }) => {
            variants.iter().any(|v| matches!(v, Ty::Array { .. }))
                && variants.iter().all(|v| matches!(v, Ty::Array { .. } | Ty::Nil))
        }
        _ => false,
    }
}

/// `[v1, v2]`, a literal `in:` list as an expression.
fn literal_list(values: &[Literal]) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Array {
            elements: values.iter().map(|lit| Expr::new(Span::synthetic(), ExprNode::Lit { value: lit.clone() })).collect(),
            style: ArrayStyle::Brackets,
        },
    )
}

/// Inline `validates :attr, exclusion: { in: … }`, Rails' "is reserved":
///   if [v1, v2].include?(@attr)            # a value list
///   if @attr.is_a?(Numeric) && @attr >= begin && @attr <= end   # a range
///     errors << "attr is reserved"
///   end
/// `nil` is reserved only when the list names it (`in: [nil, …]`), as
/// Rails' `ExclusionValidator` has no implicit `allow_nil`; a numeric
/// range's `cover?` is false for it (and for any non-numeric value).
fn inline_exclusion_check(
    msgs: Messages,
    attr: &Symbol,
    values: &[Literal],
    range: Option<&crate::dialect::InclusionRange>,
) -> Expr {
    let attr_ivar = ivar(attr);
    let reserved = if let Some(range) = range {
        let begin = Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Float { value: range.begin } },
        );
        let end = Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Float { value: range.end } },
        );
        let numeric = is_a_check(&attr_ivar, "Numeric");
        let from_begin = send(attr_ivar.clone(), ">=", vec![begin]);
        let to_end = send(attr_ivar.clone(), if range.exclusive { "<" } else { "<=" }, vec![end]);
        bool_op(BoolOpKind::And, numeric, bool_op(BoolOpKind::And, from_begin, to_end))
    } else {
        let array_lit = Expr::new(
            Span::synthetic(),
            ExprNode::Array {
                elements: values
                    .iter()
                    .map(|lit| Expr::new(Span::synthetic(), ExprNode::Lit { value: lit.clone() }))
                    .collect(),
                style: ArrayStyle::Brackets,
            },
        );
        send(array_lit, "include?", vec![attr_ivar])
    };
    let push_err =
        errors_push(attr.as_str(), msgs.error(attr.as_str(), "exclusion", &Default::default()));
    if_with_nil_else(reserved, push_err)
}

/// Rails' `ConfirmationValidator`: a `<attr>_confirmation` that was given and differs (by `casecmp` for a String
/// when not case-sensitive) is an error on the confirmation, naming the attribute.
fn inline_confirmation_check(msgs: Messages, attr: &Symbol, case_sensitive: bool, attr_ty: Option<&Ty>) -> Expr {
    let confirmation_name = format!("{}_confirmation", attr.as_str());
    let confirmation = ivar(&Symbol::from(confirmation_name.as_str()));
    let value = ivar(attr);
    let casecmp = send(send(value.clone(), "casecmp", vec![confirmation.clone()]), "==", vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: 0 } })]);
    let equal = send(value.clone(), "==", vec![confirmation.clone()]);
    // Not the column's type alone: Rails asks the value `is_a?(String)`, and a nil one compares by `==`.
    let same = match (case_sensitive, peel_nilable(attr_ty).0) {
        (true, _) => equal,
        (false, Some(Ty::Str)) => bool_op(BoolOpKind::And, send(send(value, "nil?", vec![]), "!", vec![]), casecmp),
        (false, None) => Expr::new(
            Span::synthetic(),
            ExprNode::If { cond: is_a_check(&value, "String"), then_branch: casecmp, else_branch: equal },
        ),
        (false, Some(_)) => equal,
    };
    let differs = bool_op(BoolOpKind::And, send(send(confirmation, "nil?", vec![]), "!", vec![]), send(same, "!", vec![]));
    let human = msgs.0.map(|m| m.human_attribute_name(attr.as_str())).unwrap_or_else(|| crate::i18n::humanize(attr.as_str()));
    if_with_nil_else(
        differs,
        errors_push(&confirmation_name, msgs.error(&confirmation_name, "confirmation", &ErrorOpts { attribute: Some(human), ..Default::default() })),
    )
}

/// Inline `validates :attr, acceptance: { accept: [...], allow_nil: }`.
/// Rails 8.1.4's `AcceptanceValidator` adds `:accepted` unless
/// `Array(accept).include?(value)`, and skips nil unless `allow_nil:
/// false`:
///   if !@attr.nil? && !(@attr == "1" || @attr == true)
///     errors << "attr must be accepted"
///   end
/// The test is one `==` per accepted value, which every target compiles
/// against any field type. A strict target's field is its column's type,
/// so a Boolean column compares only the Boolean values (Rails casts the
/// input before validating, and a cast `"1"` is `true`), and a String or
/// Integer column only those; with none left, nothing is accepted. The
/// ruby family compares them all, as Rails' `include?` does, except on a
/// Boolean column: its writer stores the input uncast, so the check reads
/// `ActiveSupport.cast_boolean(@attr)` (`"yes"` is `true`, `""` nil).
fn inline_acceptance_check(
    msgs: Messages,
    attr: &Symbol,
    accept: &[Literal],
    allow_nil: bool,
    attr_ty: Option<&Ty>,
    runtime_relation: super::RuntimeRelation,
) -> Expr {
    let (inner_ty, nilable) = peel_nilable(attr_ty);
    let boolean_column = matches!(inner_ty, Some(Ty::Bool));
    // The ruby family's column writer stores the input uncast, so a
    // Boolean column is cast here, as Rails casts it before validating.
    let cast = (runtime_relation == super::RuntimeRelation::Present && boolean_column).then(|| {
        let mut cast = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] })),
                method: Symbol::from("cast_boolean"),
                args: vec![ivar(attr)],
                block: None,
                parenthesized: true,
            },
        );
        cast.ty = Some(Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() });
        cast
    });
    let value = match (&cast, runtime_relation, nilable, inner_ty) {
        (Some(cast), ..) => cast.clone(),
        (None, super::RuntimeRelation::Absent, true, Some(inner)) => narrowed_ivar(attr, inner),
        _ => ivar(attr),
    };
    let keeps = |lit: &Literal| match (runtime_relation, inner_ty) {
        (_, Some(Ty::Bool)) => matches!(lit, Literal::Bool { .. }),
        (super::RuntimeRelation::Present, _) | (_, None) => true,
        (_, Some(Ty::Str)) => matches!(lit, Literal::Str { .. }),
        (_, Some(Ty::Int)) => matches!(lit, Literal::Int { .. }),
        _ => false,
    };
    let accepted = accept
        .iter()
        .filter(|lit| keeps(lit))
        .map(|lit| send(value.clone(), "==", vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: lit.clone() })]))
        .reduce(|acc, eq| bool_op(BoolOpKind::Or, acc, eq))
        .unwrap_or_else(|| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } }));
    let rejected = send(accepted, "!", vec![]);
    let nil = send(cast.unwrap_or_else(|| ivar(attr)), "nil?", vec![]);
    // A nil value is skipped under allow_nil and rejected otherwise; the
    // comparisons read the narrowed value behind the nil test.
    let invalid = if allow_nil {
        bool_op(BoolOpKind::And, send(nil, "!", vec![]), rejected)
    } else {
        bool_op(BoolOpKind::Or, nil, rejected)
    };
    let push_err = errors_push(attr.as_str(), msgs.error(attr.as_str(), "accepted", &Default::default()));
    if_with_nil_else(invalid, push_err)
}

/// Inline `validates :attr, format: { with: /pattern/ }`. Rails 8.1.4's
/// `FormatValidator` matches `value.to_s`, so nil is checked as `""` and
/// a non-String value by its String form (`true` passes `/\Atrue\z/`).
///   if !/pattern/.match?(@attr.to_s)
///     errors << "attr is invalid"
///   end
/// On the ruby family that is the whole check. A strict target's field
/// is its column's type: a String column matches the value itself, any
/// other matches its `to_s`, and a nullable column matches `""` for nil
/// (`(@attr.nil? && /pattern/.match?("")) || (!@attr.nil? &&
/// /pattern/.match?(<narrowed>))`), unless `allow_nil:` / `allow_blank:`
/// already skips nil.
/// The runtime helper's `with.nil?` guard is unnecessary — the
/// pattern is a known literal at lower time.
fn inline_format_check(
    msgs: Messages,
    attr: &Symbol,
    pattern: &str,
    flags: &str,
    without: bool,
    attr_ty: Option<&Ty>,
    nil_skipped: bool,
    runtime_relation: super::RuntimeRelation,
) -> Expr {
    let matches = |value: Expr| {
        let regex_lit = Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: Literal::Regex { pattern: pattern.to_string(), flags: flags.to_string() },
            },
        );
        send(regex_lit, "match?", vec![value])
    };
    let matched = match runtime_relation {
        super::RuntimeRelation::Present => matches(send(ivar(attr), "to_s", vec![])),
        super::RuntimeRelation::Absent => {
            let (attr_ty, nilable) = peel_nilable(attr_ty);
            let value = match (nilable, attr_ty) {
                (true, Some(inner)) => narrowed_ivar(attr, inner),
                _ => ivar(attr),
            };
            let string_form = match attr_ty {
                Some(Ty::Str) => value,
                _ => send(value, "to_s", vec![]),
            };
            if nilable && !nil_skipped {
                // Two guarded disjuncts rather than a conditional
                // expression, which Go has no spelling for.
                let empty = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: String::new() } });
                let nil = send(ivar(attr), "nil?", vec![]);
                let present = send(nil.clone(), "!", vec![]);
                bool_op(
                    BoolOpKind::Or,
                    bool_op(BoolOpKind::And, nil, matches(empty)),
                    bool_op(BoolOpKind::And, present, matches(string_form)),
                )
            } else {
                matches(string_form)
            }
        }
    };
    let invalid = if without {
        matched
    } else {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(matched),
                method: Symbol::from("!"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };
    let push_err = errors_push(attr.as_str(), msgs.error(attr.as_str(), "invalid", &Default::default()));
    if_with_nil_else(invalid, push_err)
}

/// Inline `validates :attr, length: { minimum: M, maximum: N }`.
///
/// Rails' `LengthValidator` (8.1.4) does not treat nil as "skip" for
/// every bound. With `allow_nil` unset, a nil value fails `:minimum`
/// (the error is added without consulting the length) and is skipped
/// for a lone `:maximum` (`skip_nil_check?`). `allow_nil: true` skips
/// the whole check. `allow_nil: false` fails both bounds on nil.
///
/// The `is` (exact length) option isn't in the current ValidationRule
/// shape; left for when the IR adds it.
fn inline_length_check(
    msgs: Messages,
    attr: &Symbol,
    min: Option<usize>,
    max: Option<usize>,
    is: Option<usize>,
    message: Option<&str>,
    attr_ty: Option<&Ty>,
    allow_nil: Option<bool>,
) -> Vec<Expr> {
    let (attr_ty, nilable) = peel_nilable(attr_ty);
    // Same narrowing as the presence check: the caller guards the
    // length computation with `!@attr.nil?`, so the read inside it is
    // the nil-excluded value.
    let attr_ivar = match (nilable, attr_ty) {
        (true, Some(inner)) => narrowed_ivar(attr, inner),
        _ => ivar(attr),
    };
    // Compute `len`. When the attr's column type is statically known
    // (Str / Array), drop the `is_a?` discrimination — `body : String`
    // can never be an Array, and tsc narrows the dead branch to
    // `never` and rejects the subsequent `.length`. Generic three-way
    // form retained for unknown/dynamic attrs.
    let length_send = send(attr_ivar.clone(), "length", vec![]);
    let len_expr = match attr_ty {
        Some(Ty::Str) | Some(Ty::Array { .. }) => length_send,
        _ => {
            // Not 0: Rails measures a value without `length` by its text (`value.to_s.length`), so `42` is two long.
            let text_length = send(send(attr_ivar.clone(), "to_s", vec![]), "length", vec![]);
            let hash_or_text = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: is_a_check(&attr_ivar, "Hash"),
                    then_branch: length_send.clone(),
                    else_branch: text_length,
                },
            );
            let inner_else = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: is_a_check(&attr_ivar, "Array"),
                    then_branch: length_send.clone(),
                    else_branch: hash_or_text,
                },
            );
            Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: is_a_check(&attr_ivar, "String"),
                    then_branch: length_send,
                    else_branch: inner_else,
                },
            )
        }
    };
    let len_var = Symbol::from("len");
    let len_assign = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: crate::expr::LValue::Var {
                id: crate::ident::VarId(0),
                name: len_var.clone(),
            },
            value: len_expr,
        },
    );
    let len_read = Expr::new(
        Span::synthetic(),
        ExprNode::Var { id: crate::ident::VarId(0), name: len_var },
    );

    let mut inner_stmts: Vec<Expr> = vec![len_assign];
    let mut nil_errors: Vec<Expr> = Vec::new();
    // One pass over the two bounds. `nil_fails_bound` is Rails'
    // `skip_nil_check?` plus `allow_nil`: unset fails minimum only,
    // `true` skips nil, `false` fails both.
    for (bound, n, kind, op) in [
        (LengthBound::Min, min, "too_short", "<"),
        (LengthBound::Max, max, "too_long", ">"),
        (LengthBound::Is, is, "wrong_length", "!="),
    ] {
        let Some(n) = n else { continue };
        let cmp = send(
            len_read.clone(),
            op,
            vec![Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Int { value: n as i64 } },
            )],
        );
        let push = length_error_push(&msgs, attr, kind, n, message);
        inner_stmts.push(if_with_nil_else(cmp, push));
        if nil_fails_bound(bound, allow_nil) {
            nil_errors.push(length_error_push(&msgs, attr, kind, n, message));
        }
    }
    let body_seq = seq(inner_stmts);

    // The guard tests the RAW ivar. `attr_ivar` above may be the
    // narrowed `Cast` read, which is what the non-nil arm exists to
    // make safe.
    let nil_check = send(ivar(attr), "nil?", vec![]);
    let not_nil = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(nil_check.clone()),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    if nil_errors.is_empty() {
        // `allow_nil: true`, or a lone maximum (Rails skips nil).
        return vec![if_with_nil_else(not_nil, body_seq)];
    }
    let nil_arm = if nil_errors.len() == 1 {
        nil_errors.pop().unwrap()
    } else {
        seq(nil_errors)
    };
    vec![Expr::new(
        Span::synthetic(),
        ExprNode::If { cond: nil_check, then_branch: nil_arm, else_branch: body_seq },
    )]
}

enum LengthBound {
    Min,
    Max,
    Is,
}

/// Whether a nil value fails this bound. `None` is Rails' default
/// (`skip_nil_check?` is true only for `:maximum`), not a missing flag.
fn nil_fails_bound(bound: LengthBound, allow_nil: Option<bool>) -> bool {
    match allow_nil {
        Some(true) => false,
        Some(false) => true,
        None => matches!(bound, LengthBound::Min | LengthBound::Is),
    }
}

fn length_error_push(msgs: &Messages, attr: &Symbol, kind: &str, n: usize, message: Option<&str>) -> Expr {
    let msg = match message {
        Some(m) => msgs.error(
            attr.as_str(),
            kind,
            &ErrorOpts { message: Some(m.to_string()), ..ErrorOpts::count(n) },
        ),
        None => msgs.error(attr.as_str(), kind, &ErrorOpts::count(n)),
    };
    errors_push(attr.as_str(), msg)
}

/// Inline `validates :attr, numericality: { ... }`.
///   if @attr.nil? || !@attr.is_a?(Numeric)
///     errors << "attr is not a number"
///   else
///     errors << "attr must be an integer" if !@attr.is_a?(Integer)  # if only_integer, the bounds in its else
///     errors << "attr must be greater than G" if @attr <= G      # one per bound, in Rails' order
///     __numericality_bound_2 = ActiveSupport.numericality_bound(self.limit)  # a bound the record answers
///   end
/// The if/else form keeps subsequent rules on other attrs running:
/// no early `return` from within `def validate`.
fn inline_numericality_check(
    msgs: Messages,
    attr: &Symbol,
    only_integer: bool,
    fixed_bounds: [Option<f64>; 6],
    in_range: Option<&crate::dialect::InclusionRange>,
    read_bounds: &[(Symbol, Expr)],
) -> Vec<Expr> {
    let attr_ivar = ivar(attr);
    // `@attr.nil? || !@attr.is_a?(Numeric)` — the "not a number" guard.
    let nil_check = send(attr_ivar.clone(), "nil?", vec![]);
    let is_numeric = is_a_check(&attr_ivar, "Numeric");
    let not_numeric = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(is_numeric),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let bad_cond = bool_op(BoolOpKind::Or, nil_check, not_numeric);
    let nan_msg = errors_push(attr.as_str(), msgs.error(attr.as_str(), "not_a_number", &Default::default()));

    // Build the else-branch Seq of per-option checks, in the order Rails runs them.
    let mut else_stmts: Vec<Expr> = Vec::new();
    let float = |n: f64| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Float { value: n } });
    for (slot, (option, failing_op)) in crate::ingest::NUMERIC_BOUNDS.iter().zip(["<=", "<", "!=", ">=", ">", "=="]).enumerate() {
        let read = read_bounds.iter().find(|(o, _)| o.as_str() == *option).map(|(_, bound)| bound);
        let fixed = match read.map(|bound| &*bound.node) {
            Some(ExprNode::Lit { value: Literal::Float { value } }) => {
                let count = if *value == value.trunc() { format!("{value:.1}") } else { value.to_string() };
                Some((*value, count))
            }
            Some(_) => None,
            None => fixed_bounds[slot].map(|n| (n, format_float(n))),
        };
        if let Some((n, count)) = fixed {
            let msg = msgs.error(attr.as_str(), option, &ErrorOpts::count(count));
            else_stmts.push(if_with_nil_else(send(attr_ivar.clone(), failing_op, vec![float(n)]), errors_push(attr.as_str(), msg)));
        } else if let Some(bound) = read {
            let name = format!("__numericality_bound_{slot}");
            let var = Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(name.as_str()) });
            let support = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] });
            else_stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from(name.as_str()) },
                    value: send(support, "numericality_bound", vec![bound.clone()]),
                },
            ));
            let fails = send(attr_ivar.clone(), failing_op, vec![var.clone()]);
            else_stmts.push(if_with_nil_else(fails, read_bound_error(msgs, attr, option, &var)));
        }
    }
    // `in: a..b`: `@attr < a || @attr > b` (`>= b` for `a...b`), and
    // Rails' message names the range as `Range#inspect` prints it.
    if let Some(range) = in_range {
        let below = send(attr_ivar.clone(), "<", vec![float(range.begin)]);
        let above = send(attr_ivar.clone(), if range.exclusive { ">=" } else { ">" }, vec![float(range.end)]);
        let dots = if range.exclusive { "..." } else { ".." };
        let msg = msgs.error(
            attr.as_str(),
            "in",
            &ErrorOpts::count(format!("{}{dots}{}", format_float(range.begin), format_float(range.end))),
        );
        else_stmts.push(if_with_nil_else(bool_op(BoolOpKind::Or, below, above), errors_push(attr.as_str(), msg)));
    }
    if only_integer {
        let is_int = is_a_check(&attr_ivar, "Integer");
        let not_int = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(is_int),
                method: Symbol::from("!"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let msg = errors_push(attr.as_str(), msgs.error(attr.as_str(), "not_an_integer", &Default::default()));
        // Rails returns there: a value that is not an integer is not compared with a bound.
        else_stmts = vec![if else_stmts.is_empty() {
            if_with_nil_else(not_int, msg)
        } else {
            Expr::new(Span::synthetic(), ExprNode::If { cond: not_int, then_branch: msg, else_branch: seq(else_stmts) })
        }];
    }
    // If the else has no stmts, just use the if-form (the rule has
    // only the implicit "is a number" check). Otherwise wrap in
    // if/else with both branches populated.
    if else_stmts.is_empty() {
        return vec![if_with_nil_else(bad_cond, nan_msg)];
    }
    let else_branch = seq(else_stmts);
    vec![Expr::new(
        Span::synthetic(),
        ExprNode::If { cond: bad_cond, then_branch: nan_msg, else_branch },
    )]
}

/// Float literal formatter that matches Ruby's default `to_s` shape
/// for whole numbers: `5.0` → "5", `0.5` → "0.5". Matches the runtime
/// helper's `#{greater_than}` interpolation output so error messages
/// agree across inline and helper-call paths.
fn format_float(n: f64) -> String {
    if n == n.trunc() {
        // Through `i128`: `2**63` is a whole f64 that `as i64` would
        // saturate to `i64::MAX`.
        format!("{}", n as i128)
    } else {
        format!("{n}")
    }
}

/// Rewrite synthesized `on:` context guards for a class outside Active
/// Record, whose `valid?` has no context when none is given: drop the `self.validation_context.nil?` /
/// `self.persisted?` fallback so `valid?` with no context never calls `persisted?`,
/// while explicit `valid?(:create)` / `valid?(:update)` still match Rails.
fn strip_persisted_context_fallback(expr: &Expr) -> Expr {
    // Not an app's own `if: -> { validation_context.nil? || … }`, which has its source's span.
    fn is_ctx_read(e: &Expr) -> bool {
        e.span.is_synthetic() && matches!(
            &*e.node,
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "validation_context" && args.is_empty() && matches!(&*r.node, ExprNode::SelfRef)
        )
    }
    fn is_ctx_nil(e: &Expr) -> bool {
        matches!(
            &*e.node,
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "nil?" && args.is_empty() && is_ctx_read(r)
        )
    }
    fn is_persisted_check(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "persisted?" && args.is_empty() && matches!(&*r.node, ExprNode::SelfRef) => true,
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "!" && args.is_empty() => is_persisted_check(r),
            _ => false,
        }
    }
    fn is_nil_persisted_and(e: &Expr) -> bool {
        matches!(
            &*e.node,
            ExprNode::BoolOp { op: BoolOpKind::And, left, right, .. }
                if is_ctx_nil(left) && is_persisted_check(right)
        )
    }
    match &*expr.node {
        ExprNode::BoolOp { op: BoolOpKind::Or, left, right, surface } => {
            if is_nil_persisted_and(left) || is_ctx_nil(left) {
                return strip_persisted_context_fallback(right);
            }
            Expr::new(
                expr.span,
                ExprNode::BoolOp {
                    op: BoolOpKind::Or,
                    surface: *surface,
                    left: strip_persisted_context_fallback(left),
                    right: strip_persisted_context_fallback(right),
                },
            )
        }
        ExprNode::BoolOp { op: BoolOpKind::And, left, right, surface } => Expr::new(
            expr.span,
            ExprNode::BoolOp {
                op: BoolOpKind::And,
                surface: *surface,
                left: strip_persisted_context_fallback(left),
                right: strip_persisted_context_fallback(right),
            },
        ),
        _ => expr.clone(),
    }
}

/// What a baked message needs from its model: the attribute's
/// `human_attribute_name` and the locale's `errors.format`.
#[derive(Clone, Copy, Default)]
/// The second field is a validation's own `message:` String, used in
/// place of each error's default (see [`Messages::error`]).
/// The last is a Proc `message:`'s body, which stands where the String would.
pub(crate) struct Messages<'a>(pub(crate) Option<&'a Model>, pub(crate) Option<&'a str>, pub(crate) Option<&'a str>, pub(crate) Option<&'a Expr>, pub(crate) Option<&'a [Symbol]>);

/// Holds a Proc `message:`'s place while the text around it is worked out.
const PROC_TEXT: &str = "\u{1}message\u{1}";
/// The local the texts read it from: Rails calls the Proc once for a read of the errors.
const PROC_LOCAL: &str = "__message";

use crate::i18n::ErrorOpts;

impl Messages<'_> {
    /// The full message Rails stores for an error of `kind` on `attr`, with the error it records.
    fn error(&self, attr: &str, kind: &str, opts: &ErrorOpts) -> Message {
        // A rule-level message (Length's) already in `opts` wins; else the
        // validation's own `message:`, which the lookup uses after a
        // model-specific translation, as Rails' `generate_message` does.
        let overridden;
        let own = self.1.or(self.3.map(|_| PROC_TEXT));
        let (opts, lookup_kind) = match (own, self.2, &opts.message) {
            (_, _, Some(_)) => (opts, kind),
            (Some(message), _, None) => {
                overridden = ErrorOpts { message: Some(message.to_string()), ..opts.clone() };
                (&overridden, kind)
            }
            (None, Some(message_key), None) => (opts, message_key),
            (None, None, None) => (opts, kind),
        };
        let default = crate::i18n::ModelI18n::default();
        let i18n = self.0.map(|m| &m.i18n).unwrap_or(&default);
        let bare = i18n.error(attr, lookup_kind, opts);
        // Not a message of the locale files for this very model and attribute, which wins over the Proc.
        let proc = self.3.filter(|_| bare.iter().any(|p| matches!(p, crate::i18n::Part::Text(text) if text.contains(PROC_TEXT))));
        let parts = |p| value_parts_expr(p, attr);
        Message {
            proc: proc.cloned(),
            full: parts(i18n.full_error(attr, lookup_kind, opts)),
            kind: kind.to_string(),
            bare: parts(bare),
            // The others carry `count:`, `value:` or `attribute:` beside the type in Rails' `details`.
            optionless: matches!(kind, "blank" | "present" | "required" | "accepted" | "password_too_long"),
            strict: self.4.map(<[Symbol]>::to_vec),
        }
    }
}

fn proc_local() -> Expr {
    let mut local = Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(PROC_LOCAL) });
    local.ty = Some(Ty::Str);
    local
}

/// A message's parts as one String expression, `%{value}` read as
/// `attr.to_s`: what I18n renders (nil as ""), and a String on every
/// target, where a nullable field's bare read is an `Option` a strict
/// target can't interpolate.
fn value_parts_expr(parts: Vec<crate::i18n::Part>, attr: &str) -> Expr {
    if parts.iter().any(|p| matches!(p, crate::i18n::Part::Text(text) if text.contains(PROC_TEXT))) {
        let local = || proc_local();
        if matches!(parts.as_slice(), [crate::i18n::Part::Text(text)] if text == PROC_TEXT) {
            return local();
        }
        let mut pieces = Vec::new();
        for part in parts {
            // Not `%{value}` beside it: only `errors.format` stands around the Proc's text, and it names none.
            let crate::i18n::Part::Text(text) = part else { continue };
            for (i, text) in text.split(PROC_TEXT).enumerate() {
                if i > 0 {
                    pieces.push(crate::expr::InterpPart::Expr { expr: local() });
                }
                if !text.is_empty() {
                    pieces.push(crate::expr::InterpPart::Text { value: text.to_string() });
                }
            }
        }
        return Expr::new(Span::synthetic(), ExprNode::StringInterp { parts: pieces });
    }
    if !parts.iter().any(|p| matches!(p, crate::i18n::Part::Value)) {
        return crate::lower::errors_add::parts_expr(Span::synthetic(), parts, None, attr);
    }
    let pieces = parts
        .into_iter()
        .map(|p| match p {
            crate::i18n::Part::Text(value) => crate::expr::InterpPart::Text { value },
            crate::i18n::Part::Value => crate::expr::InterpPart::Expr {
                expr: send(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Send { recv: None, method: Symbol::from(attr), args: vec![], block: None, parenthesized: false },
                    ),
                    "to_s",
                    vec![],
                ),
            },
        })
        .collect();
    Expr::new(Span::synthetic(), ExprNode::StringInterp { parts: pieces })
}

pub(crate) struct Message {
    /// What [`PROC_LOCAL`] holds in the two texts.
    proc: Option<Expr>,
    full: Expr,
    kind: String,
    bare: Expr,
    optionless: bool,
    /// The class a `strict:` rule raises in place of recording the error.
    strict: Option<Vec<Symbol>>,
}

// ── IR helpers ────────────────────────────────────────────────

fn send(recv: Expr, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from(method),
            args,
            block: None,
            parenthesized: true,
        },
    )
}

#[derive(Clone, Copy)]
enum AttachmentKind {
    One,
    Many,
}

/// Whether `attr` is a `has_one_attached` / `has_many_attached` the
/// model declares.
fn attachment_kind(model: &Model, attr: &Symbol) -> Option<AttachmentKind> {
    if crate::lower::attached::attached_attrs(model).iter().any(|(_, a)| a == attr) {
        Some(AttachmentKind::One)
    } else if crate::lower::attached::many_attached_attrs(model).iter().any(|(_, a)| a == attr) {
        Some(AttachmentKind::Many)
    } else {
        None
    }
}

/// The attachment is blank — Rails' `Attached::One#blank?` (`!attached?`)
/// and `Attached::Many`'s `attachments.empty?`, which both read the
/// change staged by the writer before the saved rows:
///
/// ```ruby
/// @image_pending.nil? && !image.attached?   # has_one_attached
/// !images.attached?                         # has_many_attached
/// ```
///
/// The staged half is what makes `Photo.new(image: file).valid?` true:
/// validation runs before the save that writes the attachment row. Only
/// `has_one_attached` has a synthesized writer (`lower::attached`), and
/// only when the model does not define the reader itself; a
/// `has_many_attached` attaches through the proxy, which writes its rows
/// at once.
fn attachment_blank_cond(model: &Model, attr: &Symbol, kind: AttachmentKind) -> Expr {
    let reader = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: None, method: attr.clone(), args: vec![], block: None, parenthesized: false },
    );
    let not_attached = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(send(reader, "attached?", vec![])),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let staged_writer = matches!(kind, AttachmentKind::One)
        && !super::model_defines_instance_method(model, attr);
    if !staged_writer {
        return not_attached;
    }
    let pending = Expr::new(
        Span::synthetic(),
        ExprNode::Ivar { name: Symbol::from(format!("{}_pending", attr.as_str())) },
    );
    bool_op(BoolOpKind::And, send(pending, "nil?", vec![]), not_attached)
}

fn bool_op(op: BoolOpKind, left: Expr, right: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::BoolOp { op, surface: BoolOpSurface::default(), left, right },
    )
}

fn is_a_check(value: &Expr, class_name: &str) -> Expr {
    let class_const = Expr::new(
        Span::synthetic(),
        ExprNode::Const { path: vec![Symbol::from(class_name)] },
    );
    send(value.clone(), "is_a?", vec![class_const])
}

/// `errors << <msg_expr>` and `error_details << ActiveRecord::ErrorDetail.new(...)` —
/// pushes a String literal onto the `errors` collection, and the
/// error it records onto its index-for-index companion. `errors` is reached via implicit-self Send (the same
/// shape every existing validates_*_of helper produces inside the
/// Validations module).
fn errors_push(attribute: &str, msg: Message) -> Expr {
    let errors_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: None,
            method: Symbol::from("errors"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let kind = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: msg.kind } });
    let push = match msg.strict {
        Some(path) => {
            let class = Expr::new(Span::synthetic(), ExprNode::Const { path });
            Expr::new(Span::synthetic(), ExprNode::Raise { value: send(class, "new", vec![msg.full]) })
        }
        None => crate::lower::errors_add::attributed_push(send(errors_call, "<<", vec![msg.full]), None, attribute, kind, true, msg.optionless, msg.bare, Span::synthetic()),
    };
    let Some(proc) = msg.proc else { return push };
    let target = crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from(PROC_LOCAL) };
    seq(vec![Expr::new(Span::synthetic(), ExprNode::Assign { target, value: proc }), push])
}

fn if_with_nil_else(cond: Expr, then_branch: Expr) -> Expr {
    let nil_lit = Expr::new(
        Span::synthetic(),
        ExprNode::Lit { value: Literal::Nil },
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::If { cond, then_branch, else_branch: nil_lit },
    )
}

#[cfg(test)]
mod tests {
    //! Unit tests per ValidationRule arm. Replaces the deleted
    //! `runtime/ruby/test/active_record/validations_test.rb` framework
    //! test, which tested the runtime `validates_*_of` helper methods —
    //! a surface no Group 1 target dispatches into any more (Phase 2.5(a)
    //! inlines every validates declaration here).
    //!
    //! Each test calls the inline helper directly and asserts on the
    //! error-message strings the lowered IR emits, since the error text
    //! is the user-visible contract. Structural shape is covered
    //! implicitly: the message-collection walker only reaches strings
    //! that sit at `errors << "..."` positions.
    use super::*;
    use crate::ident::ClassId;

    /// Walk an `Expr` tree and collect every string literal that's the
    /// RHS of an `errors << "..."` send (the canonical error-push shape
    /// emitted by `errors_push`). Used to assert which error messages
    /// the lowerer arms produce.
    fn collect_error_messages(expr: &Expr) -> Vec<String> {
        let mut out = Vec::new();
        walk(expr, &mut out);
        out
    }

    fn walk(expr: &Expr, out: &mut Vec<String>) {
        match expr.node.as_ref() {
            ExprNode::Send { recv, method, args, .. } => {
                if method.as_str() == "<<" {
                    if let Some(r) = recv.as_ref() {
                        if let ExprNode::Send { method: m, recv: None, .. } = r.node.as_ref() {
                            if m.as_str() == "errors" {
                                if let Some(arg) = args.first() {
                                    if let ExprNode::Lit { value: Literal::Str { value } } =
                                        arg.node.as_ref()
                                    {
                                        out.push(value.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(r) = recv {
                    walk(r, out);
                }
                for a in args {
                    walk(a, out);
                }
            }
            ExprNode::BoolOp { left, right, .. } => {
                walk(left, out);
                walk(right, out);
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                walk(cond, out);
                walk(then_branch, out);
                walk(else_branch, out);
            }
            ExprNode::Seq { exprs } => {
                for e in exprs {
                    walk(e, out);
                }
            }
            ExprNode::Assign { value, .. } => walk(value, out),
            _ => {}
        }
    }

    fn attr() -> Symbol {
        Symbol::from("title")
    }

    #[test]
    fn presence_emits_blank_error() {
        let expr = inline_presence_check(Messages::default(), &attr(), None, super::super::RuntimeRelation::Absent);
        assert_eq!(collect_error_messages(&expr), vec!["Title can't be blank"]);
    }

    #[test]
    fn presence_str_typed_attr_drops_is_a_array_branch() {
        // Statically-typed string attr: the `is_a?(Array) && ...` arm
        // must drop out, otherwise tsc narrows the dead branch to
        // `never` and rejects the subsequent `.length` access.
        let expr = inline_presence_check(Messages::default(), &attr(), Some(&Ty::Str), super::super::RuntimeRelation::Absent);
        let dbg = format!("{:?}", expr);
        assert!(
            !dbg.contains("\"Array\""),
            "Str-typed attr should drop is_a?(Array); tree: {dbg}",
        );
    }

    #[test]
    fn presence_array_typed_attr_drops_is_a_string_branch() {
        let expr = inline_presence_check(Messages::default(), &attr(), Some(&Ty::Array { elem: std::sync::Arc::new(Ty::Str) }), super::super::RuntimeRelation::Absent);
        let dbg = format!("{:?}", expr);
        assert!(
            !dbg.contains("\"String\""),
            "Array-typed attr should drop is_a?(String); tree: {dbg}",
        );
    }

    #[test]
    fn absence_emits_must_be_blank_error() {
        let expr = inline_absence_check(Messages::default(), &attr(), None, super::super::RuntimeRelation::Absent);
        assert_eq!(collect_error_messages(&expr), vec!["Title must be blank"]);
    }

    #[test]
    fn length_min_only_emits_too_short() {
        let exprs = inline_length_check(Messages::default(), &attr(), Some(5), None, None, None, None, None);
        assert_eq!(exprs.len(), 1, "length lowers to one outer expression");
        let msgs: Vec<String> = exprs.iter().flat_map(collect_error_messages).collect();
        // Nil fails the minimum outright, and a present value fails when shorter.
        assert_eq!(
            msgs,
            vec![
                "Title is too short (minimum is 5 characters)",
                "Title is too short (minimum is 5 characters)",
            ],
        );
        let (cond, then_branch, else_branch) = root_if(&exprs);
        assert!(is_nil_predicate(cond), "nil takes the too-short arm");
        assert_eq!(collect_error_messages(then_branch), vec!["Title is too short (minimum is 5 characters)"]);
        assert!(!is_nil_lit(else_branch), "the present value still measures length");
    }

    #[test]
    fn length_max_only_skips_nil() {
        let exprs = inline_length_check(Messages::default(), &attr(), None, Some(100), None, None, None, None);
        let msgs: Vec<String> = exprs.iter().flat_map(collect_error_messages).collect();
        assert_eq!(msgs, vec!["Title is too long (maximum is 100 characters)"]);
        let (cond, _, else_branch) = root_if(&exprs);
        assert!(is_not_nil(cond), "a lone maximum skips nil, as Rails does");
        assert!(is_nil_lit(else_branch));
    }

    #[test]
    fn length_allow_nil_skips_the_minimum() {
        let exprs = inline_length_check(
            Messages::default(),
            &attr(),
            Some(5),
            None,
            None,
            None,
            None,
            Some(true),
        );
        let (cond, _, else_branch) = root_if(&exprs);
        assert!(is_not_nil(cond), "allow_nil skips the check when the value is nil");
        assert!(is_nil_lit(else_branch));
    }

    #[test]
    fn length_allow_nil_false_fails_a_maximum_on_nil() {
        let exprs = inline_length_check(
            Messages::default(),
            &attr(),
            None,
            Some(100),
            None,
            None,
            None,
            Some(false),
        );
        let (cond, then_branch, _) = root_if(&exprs);
        assert!(is_nil_predicate(cond));
        assert_eq!(
            collect_error_messages(then_branch),
            vec!["Title is too long (maximum is 100 characters)"],
        );
    }

    #[test]
    fn length_min_and_max_emits_both_in_order() {
        let exprs = inline_length_check(Messages::default(), &attr(), Some(5), Some(100), None, None, None, None);
        let msgs: Vec<String> = exprs.iter().flat_map(collect_error_messages).collect();
        assert_eq!(
            msgs,
            vec![
                "Title is too short (minimum is 5 characters)",
                "Title is too short (minimum is 5 characters)",
                "Title is too long (maximum is 100 characters)",
            ],
        );
    }

    fn root_if(exprs: &[Expr]) -> (&Expr, &Expr, &Expr) {
        let ExprNode::If { cond, then_branch, else_branch } = exprs[0].node.as_ref() else {
            panic!("length check is an if");
        };
        (cond, then_branch, else_branch)
    }

    fn is_nil_predicate(expr: &Expr) -> bool {
        matches!(expr.node.as_ref(), ExprNode::Send { method, .. } if method.as_str() == "nil?")
    }

    fn is_not_nil(expr: &Expr) -> bool {
        matches!(
            expr.node.as_ref(),
            ExprNode::Send { method, recv: Some(recv), .. }
                if method.as_str() == "!" && is_nil_predicate(recv)
        )
    }

    fn is_nil_lit(expr: &Expr) -> bool {
        matches!(expr.node.as_ref(), ExprNode::Lit { value: Literal::Nil })
    }

    #[test]
    fn format_emits_invalid_error() {
        let expr = inline_format_check(Messages::default(), &attr(), "[A-Z]+", "", false, None, false, crate::lower::model_to_library::RuntimeRelation::Absent);
        assert_eq!(collect_error_messages(&expr), vec!["Title is invalid"]);
    }

    /// The regex literal `inline_format_check` builds carries the
    /// flags it's given — before this, `Literal::Regex { flags: .. }`
    /// was always hardcoded empty, so a model's `i`/`m` flag never
    /// reached any emit target even once ingest stopped refusing it.
    #[test]
    fn format_check_carries_flags_into_the_regex_literal() {
        let expr = inline_format_check(Messages::default(), &attr(), "a.b", "im", false, None, false, crate::lower::model_to_library::RuntimeRelation::Absent);
        let flags = find_regex_flags(&expr).expect("expected a Regex literal in the format check");
        assert_eq!(flags, "im");
    }

    fn find_regex_flags(expr: &Expr) -> Option<String> {
        match expr.node.as_ref() {
            ExprNode::Lit {
                value: Literal::Regex { flags, .. },
            } => Some(flags.clone()),
            ExprNode::Send { recv, args, .. } => recv
                .as_ref()
                .and_then(|r| find_regex_flags(r))
                .or_else(|| args.iter().find_map(find_regex_flags)),
            ExprNode::If { cond, then_branch, else_branch } => find_regex_flags(cond)
                .or_else(|| find_regex_flags(then_branch))
                .or_else(|| find_regex_flags(else_branch)),
            ExprNode::BoolOp { left, right, .. } => {
                find_regex_flags(left).or_else(|| find_regex_flags(right))
            }
            ExprNode::Seq { exprs } => exprs.iter().find_map(find_regex_flags),
            _ => None,
        }
    }

    #[test]
    fn inclusion_emits_not_included_error() {
        let values = vec![
            Literal::Str { value: "a".into() },
            Literal::Str { value: "b".into() },
        ];
        let expr = inline_inclusion_check(Messages::default(), &attr(), &values, None);
        assert_eq!(
            collect_error_messages(&expr),
            vec!["Title is not included in the list"],
        );
    }

    #[test]
    fn numericality_bare_emits_nan_only() {
        let exprs = inline_numericality_check(Messages::default(), &attr(), false, [None; 6], None, &[]);
        let msgs: Vec<String> = exprs.iter().flat_map(collect_error_messages).collect();
        assert_eq!(msgs, vec!["Title is not a number"]);
    }

    #[test]
    fn numericality_with_gt_lt_and_only_integer_emits_all_messages() {
        let exprs = inline_numericality_check(Messages::default(), &attr(), true, [Some(0.0), None, None, Some(100.0), None, None], None, &[]);
        let msgs: Vec<String> = exprs.iter().flat_map(collect_error_messages).collect();
        // Order matches the source order in inline_numericality_check:
        // nan-msg (then-branch), then only_integer, whose else holds the bounds.
        assert_eq!(
            msgs,
            vec![
                "Title is not a number",
                "Title must be an integer",
                "Title must be greater than 0",
                "Title must be less than 100",
            ],
        );
    }

    #[test]
    fn numericality_float_bounds_format_without_trailing_zero() {
        // `format_float` matches Ruby's default `to_s` shape for whole
        // numbers: 5.0 → "5", 0.5 → "0.5". Lock the contract so error
        // messages stay byte-stable across cruby and transpiled targets.
        let exprs = inline_numericality_check(Messages::default(), &attr(), false, [Some(0.5), None, None, None, None, None], None, &[]);
        let msgs: Vec<String> = exprs.iter().flat_map(collect_error_messages).collect();
        assert!(
            msgs.iter().any(|m| m == "Title must be greater than 0.5"),
            "expected decimal preserved; got {msgs:?}",
        );
    }

    #[test]
    fn belongs_to_inline_emits_must_exist_error() {
        let assoc_name = Symbol::from("article");
        let foreign_key = Symbol::from("article_id");
        let expr = inline_belongs_to_check(
            Messages::default(),
            &assoc_name,
            &foreign_key,
            None,
            PresenceSource::KeyAndReader,
        );
        assert_eq!(collect_error_messages(&expr), vec!["Article must exist"]);
    }

    #[test]
    fn belongs_to_checks_the_target_through_its_reader_not_a_query() {
        // Rails' presence validation reads the association, so a loaded
        // or assigned target answers without asking the database. The
        // reader goes by the association's `primary_key:` itself.
        let assoc_name = Symbol::from("product");
        let foreign_key = Symbol::from("product_uuid");
        let expr = inline_belongs_to_check(
            Messages::default(),
            &assoc_name,
            &foreign_key,
            None,
            PresenceSource::KeyAndReader,
        );
        let rendered = format!("{expr:?}");
        assert!(!rendered.contains("exists?"), "the check must not probe with exists?: {rendered}");
        assert!(rendered.contains("method: Symbol(\"product\")"), "the check reads the association: {rendered}");
        assert_eq!(collect_error_messages(&expr), vec!["Product must exist"]);
    }

    #[test]
    fn polymorphic_belongs_to_checks_the_record_through_its_reader() {
        // The class to query lives in the row's `<assoc>_type` column,
        // and `target` is the assoc-name phantom — writing it out was an
        // uninitialized-constant NameError on the first save. The reader
        // dispatches on that column, so the check asks it.
        let assoc_name = Symbol::from("record");
        let foreign_key = Symbol::from("record_id");
        let expr = inline_belongs_to_check(
            Messages::default(),
            &assoc_name,
            &foreign_key,
            None,
            PresenceSource::Reader { type_column: Symbol::from("record_type"), classes: vec!["Post".to_string()] },
        );
        assert_eq!(collect_error_messages(&expr), vec!["Record must exist"]);
        let rendered = format!("{expr:?}");
        assert!(
            !rendered.contains("exists?"),
            "a polymorphic check must not query a class: {rendered}"
        );
        assert!(
            !rendered.contains("path: [Symbol(\"Record\")]"),
            "a polymorphic check names no class constant: {rendered}"
        );
        assert!(
            rendered.contains("method: Symbol(\"record\")"),
            "the check reads the association: {rendered}"
        );
        // A nil reader fails the check when the key is unset or the type
        // names a class the reader dispatches on; a kept unsaved record,
        // under the runtime's 0 key, is not nil, so it passes.
        assert!(rendered.contains("method: Symbol(\"include?\")"), "the type is checked: {rendered}");
        assert!(rendered.contains("Ivar { name: Symbol(\"record_type\") }"), "the type column: {rendered}");
    }

    #[test]
    fn a_polymorphic_belongs_to_with_no_reader_checks_only_its_key() {
        // An association whose implementors never resolved has no
        // synthesized reader to call.
        let assoc_name = Symbol::from("record");
        let foreign_key = Symbol::from("record_id");
        let expr = inline_belongs_to_check(
            Messages::default(),
            &assoc_name,
            &foreign_key,
            None,
            PresenceSource::Key,
        );
        let rendered = format!("{expr:?}");
        assert!(!rendered.contains("method: Symbol(\"record\")"), "no reader call: {rendered}");
        assert_eq!(collect_error_messages(&expr), vec!["Record must exist"]);
    }
}

/// `Union{[T, Nil]}` → `T`, for the nullable-column slot types the
/// attributes row now carries. The checks below discriminate on the
/// underlying type and narrow the read with `Cast` — the IR's
/// nilable→scalar bridge — under a `nil?` guard that short-circuits in
/// every target.
fn peel_nilable(ty: Option<&Ty>) -> (Option<&Ty>, bool) {
    match ty {
        Some(Ty::Union { variants }) if variants.len() == 2 => {
            let inner = variants.iter().find(|v| !matches!(v, Ty::Nil));
            let has_nil = variants.iter().any(|v| matches!(v, Ty::Nil));
            match (inner, has_nil) {
                (Some(i), true) => (Some(i), true),
                _ => (ty, false),
            }
        }
        other => (other, false),
    }
}

/// `Cast(@attr, T)` — the nil-excluded read. Callers place it only
/// where a preceding `nil?` disjunct/conjunct guarantees the value.
/// `value.strip`, typed as the String it is. The strict String arms ask
/// `empty?` of it; an emitter that dispatches `empty?` by the receiver's
/// type (elixir: `s == ""`) needs that type on the synthesized call,
/// which has none of its own, or it falls back to a struct dispatch.
fn stripped_str(value: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Cast { value: send(value, "strip", vec![]), target_ty: Ty::Str },
    )
}

fn narrowed_ivar(attr: &Symbol, inner: &Ty) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Cast { value: ivar(attr), target_ty: inner.clone() },
    )
}
