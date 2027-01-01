//! FormBuilder method macro-inline expansion. Translates a
//! `form.<method>(args)` Send (where `form` is the block param of a
//! surrounding `form_with do |form| ... end`) into the inline HTML
//! accumulation statements Rails' runtime FormBuilder method would
//! have rendered. No runtime FormBuilder dispatch survives in the
//! lowered output — the class can be retired in Stage 3.
//!
//! Cross-target win: every emitter consumes the same `io << "<input
//! ..."` shape; no per-target FormBuilder runtime needs to handle
//! the heterogeneous opts hash that motivated this work.

use crate::expr::{Expr, ExprNode, InterpPart, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::span::Span;

use crate::lower::view::FormBuilderMethod;

use super::walker::walk_body;

use super::{
    accumulator_append_call, lit_str, lit_sym, send, view_helpers_call, FormBuilderBinding,
    ViewCtx,
};

/// Re-export of `simplify_class_array` for form_with.rs to reuse on
/// the form-tag's `class:` opts entry. Keeps per-form-tag and
/// per-input-attr class composition in sync.
pub(crate) fn simplify_class_array_pub(v: &Expr) -> Expr {
    simplify_class_array(v)
}

/// Inline-expand `form.<method>(args)` into HTML accumulation
/// statements. Returns the io-append `Expr`s the caller splices into
/// the surrounding view's statement list. `binding` is the active
/// FormBuilder binding (form_param, model_name, record_var,
/// form_method_var); `args` is the source-form args after surface
/// classification (`classify_form_builder_args` already split the
/// field Symbol from the trailing opts Hash).
pub(super) fn emit_form_builder_inline(
    binding: &FormBuilderBinding,
    kind: FormBuilderMethod,
    args: &[Expr],
    ctx: &ViewCtx,
) -> Vec<Expr> {
    // On CRuby/JRuby, a field method whose field name is computed at render time
    // (`form.label "credentials_#{field.key}"`, `cred.text_field field.key.to_sym`)
    // delegates to `ActionView::ViewHelpers.form_builder_field` instead of
    // silently emitting an empty string.
    if ctx.dynamic_form_fields
        && let Some(field) = args.first()
        && field_symbol(Some(field)).is_none()
        && let Some(method_name) = dynamic_form_field_method(kind)
    {
        return emit_dynamic_form_field(method_name, field, &args[1..], shows_errors(kind, binding, ctx), binding, ctx);
    }
    if let Some((field, rest)) = args.split_first()
        && field_symbol(Some(field)).is_none()
        && (dynamic_form_field_method(kind).is_some() || matches!(kind, FormBuilderMethod::CollectionSelect | FormBuilderMethod::GroupedCollectionSelect))
    {
        // Without a text of its own, a label's is the attribute's human name, looked up when the page is compiled.
        let texted = kind != FormBuilderMethod::Label || rest.first().is_some_and(|text| !matches!(&*text.node, ExprNode::Hash { .. } | ExprNode::Lit { value: Literal::Nil }));
        return emit_field_named_at_render(field, texted, binding, ctx, |name, ctx| {
            let mut args = vec![name];
            args.extend_from_slice(rest);
            emit_form_builder_inline(binding, kind, &args, ctx)
        });
    }
    // Only where every option is an attribute: `select`'s `multiple:` / `include_blank:` take a literal `true`, so a
    // merged conditional one would be dropped silently there.
    let flatten = matches!(
        kind,
        FormBuilderMethod::TextField
            | FormBuilderMethod::TextArea
            | FormBuilderMethod::PasswordField
            | FormBuilderMethod::HiddenField
            | FormBuilderMethod::EmailField
            | FormBuilderMethod::UrlField
            | FormBuilderMethod::NumberField
            | FormBuilderMethod::RangeField
            | FormBuilderMethod::SearchField
            | FormBuilderMethod::TelephoneField
    );
    let has_dynamic_opts = flatten
        && args.len() >= 2
        && args[1..].iter().any(|a| !matches!(&*a.node, ExprNode::Hash { .. }) && merged_opts(a).is_none());
    if has_dynamic_opts {
        let out = emit_dynamic_input_field(kind, args.first(), &args[1..], binding, ctx);
        return wrap_field_errors(out, kind, args.first(), binding, ctx);
    }
    let (positional, opts) = split_args(args, flatten);
    let opts: Vec<(Expr, Expr)> = opts.into_iter().map(|(k, v)| (k, ground_merged(v, ctx))).collect();
    let out = match kind {
        FormBuilderMethod::Label => emit_label(
            positional.first().copied(),
            positional.get(1).copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::TextField => emit_text_field(
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::TextArea => emit_text_area(
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::RichTextArea => emit_rich_text_area(
            positional.first().copied(),
            opts.as_slice(),
            binding,
            None,
            ctx,
        ),
        FormBuilderMethod::Submit => emit_submit(
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::PasswordField => emit_valueless_input_field(
            "password",
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::FileField => emit_valueless_input_field(
            "file",
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::HiddenField => emit_hidden_field(
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        // Not `split_args`'s merge: only the hash right after the field is options, then come the checked and unchecked
        // values (lobsters passes `aria:` third, which Rails takes as the checked value).
        FormBuilderMethod::CheckBox => {
            // A second argument that is no Hash literal is still the options, read at render: it is dropped as before,
            // never taken for the checked value.
            let opts: Vec<(Expr, Expr)> = match args.get(1).map(|a| &*a.node) {
                Some(ExprNode::Hash { entries, .. }) => entries.clone(),
                _ => Vec::new(),
            };
            let values = args.get(2..).unwrap_or(&[]);
            emit_check_box(args.first(), &opts, values.first(), values.get(1), binding, ctx)
        }
        FormBuilderMethod::RadioButton => emit_radio_button(
            positional.first().copied(),
            positional.get(1).copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::Select => {
            let (field, choices, extra_pos, base_opts) = match args {
                // Not `split_args`'s: a Hash in the choices' place is the choices.
                [field, choices, rest @ ..] if matches!(&*choices.node, ExprNode::Hash { kwargs: false, .. }) => {
                    let (rest_pos, rest_opts) = split_args(rest, flatten);
                    let rest_opts: Vec<(Expr, Expr)> =
                        rest_opts.into_iter().map(|(k, v)| (k, ground_merged(v, ctx))).collect();
                    (Some(field), Some(choices), rest_pos.first().copied(), rest_opts)
                }
                _ => (
                    positional.first().copied(),
                    positional.get(1).copied(),
                    positional.get(2).copied(),
                    opts,
                ),
            };
            let mut prelude = Vec::new();
            let listed_for_ternary = opt_value(&base_opts, "multiple")
                .is_some_and(|v| matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: true } }));
            let default_selected = field_symbol(field).map(|fs| {
                let read = if listed_for_ternary { listed_value_read } else { field_value_read };
                read(binding, fs, ctx)
            });
            let merged_opts = if let Some(opt_expr) = extra_pos
                && let Some((cond_bind, expanded)) = expand_ternary_select_options(opt_expr, default_selected.as_ref(), ctx)
            {
                if let Some(bind) = cond_bind {
                    prelude.push(bind);
                }
                let mut combined: Vec<(Expr, Expr)> = expanded
                    .into_iter()
                    .map(|(k, v)| (k, ground_merged(v, ctx)))
                    .collect();
                combined.extend(base_opts);
                combined
            } else {
                base_opts
            };
            prelude.extend(emit_select(field, choices, &merged_opts, binding, ctx));
            prelude
        }
        FormBuilderMethod::CollectionSelect => {
            emit_collection_select(args, false, opts.as_slice(), binding, ctx)
        }
        FormBuilderMethod::GroupedCollectionSelect => emit_collection_select(args, true, opts.as_slice(), binding, ctx),
        FormBuilderMethod::CollectionCheckBoxes => emit_collection_check_boxes(args, None, binding, ctx)
            .unwrap_or_else(|| vec![accumulator_append_call(lit_str(String::new()), ctx)]),
        FormBuilderMethod::Button => {
            // Rails' `value ||= submit_default_value`.
            let text = button_text(&positional).cloned().unwrap_or_else(|| default_submit_text(binding, ctx));
            emit_button(Some(&text), opts.as_slice(), ctx)
        }
        // `fields_for` without a block renders nothing: its entire
        // output is what the block writes (Rails captures the block and
        // returns it; there is no block here to capture). The block form
        // is `emit_form_builder_block_inline` below. Safe-empty rather
        // than a refusal, matching `form_with`'s no-model fallback — a
        // blockless `fields_for` in a template would be dead markup in
        // Rails too.
        FormBuilderMethod::FieldsFor => {
            vec![accumulator_append_call(lit_str(String::new()), ctx)]
        }
        FormBuilderMethod::UrlField => emit_typed_input_field(
            "url",
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::EmailField => emit_typed_input_field(
            "email",
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::NumberField | FormBuilderMethod::RangeField => emit_typed_input_field(
            if kind == FormBuilderMethod::NumberField { "number" } else { "range" },
            positional.first().copied(),
            &range_bounds(&opts),
            binding,
            ctx,
        ),
        FormBuilderMethod::SearchField | FormBuilderMethod::TelephoneField => emit_typed_input_field(
            match kind {
                FormBuilderMethod::SearchField => "search",
                _ => "tel",
            },
            positional.first().copied(),
            opts.as_slice(),
            binding,
            ctx,
        ),
        FormBuilderMethod::ColorField => {
            emit_color_field(positional.first().copied(), opts.as_slice(), binding, ctx)
        }
        FormBuilderMethod::DatetimeLocalField => {
            emit_temporal_field("datetime-local", positional.first().copied(), opts.as_slice(), binding, ctx)
        }
        FormBuilderMethod::DateField => emit_temporal_field("date", positional.first().copied(), opts.as_slice(), binding, ctx),
        FormBuilderMethod::MonthField => emit_temporal_field("month", positional.first().copied(), opts.as_slice(), binding, ctx),
        FormBuilderMethod::WeekField => emit_temporal_field("week", positional.first().copied(), opts.as_slice(), binding, ctx),
        FormBuilderMethod::TimeField => emit_temporal_field("time", positional.first().copied(), opts.as_slice(), binding, ctx),
        // Not `split_args`'s merge: the options and the html options are two Hashes, and only the second is markup.
        FormBuilderMethod::TimeSelect => emit_time_select(args, binding, ctx),
        FormBuilderMethod::DateSelect => emit_date_select(args, binding, ctx),
    };
    // A collection select is a select to Rails' `field_error_proc` too.
    let wrap_kind = if matches!(kind, FormBuilderMethod::CollectionSelect | FormBuilderMethod::GroupedCollectionSelect) { FormBuilderMethod::Select } else { kind };
    wrap_field_errors(out, wrap_kind, positional.first().copied(), binding, ctx)
}

/// The `rh_<form>_<field>_errors` flag `wrap_field_errors` decides a
/// wrapper by, and its assignment, when this form's record can have
/// errors under Rails' default `field_error_proc`.
fn collection_errors_flag(binding: &FormBuilderBinding, field: &Symbol, ctx: &ViewCtx) -> Option<(String, Expr)> {
    if binding.recordless || !binding.metadata_class(ctx).is_some_and(|class| ctx.i18n.has_errors_for(class)) || leaves_field_errors(ctx) {
        return None;
    }
    let flag = format!("rh_{}_{}_errors", binding.form_param, field.as_str());
    let record = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: binding.record_var.clone() });
    let check = crate::lower::errors_index::has_errors_on(Some(record.clone()), field.as_str(), Span::synthetic());
    let value = if binding.may_be_falsy {
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: record,
                then_branch: check,
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } }),
            },
        )
    } else {
        check
    };
    let assign = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: VarId(0), name: Symbol::from(flag.as_str()) },
            value,
        },
    );
    Some((flag, assign))
}

/// `form.collection_check_boxes :invitee_ids, users, :id, :name` as
/// Rails' `Tags::CollectionCheckBoxes` renders it (actionview 8.1,
/// `collection_helpers.rb`): a hidden `name[]` with an empty value first
/// (unless `include_hidden: false`), then per item a check box — value
/// the item's id, checked when the record's value includes it, named
/// `name[]`, its id the field's id and the item's — and, with no block,
/// the item's `<label for=…>` after it. A block is the template's own
/// rendering of each item, its builder answering `check_box`, `label`,
/// `text`, `value` and `object`. `None` for a form
/// `collection_check_boxes_refusal` declines (and the analysis refuses).
///

fn emit_collection_check_boxes(
    args: &[Expr],
    block: Option<&Expr>,
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    if crate::lower::view::collection_check_boxes_refusal(args, block).is_some() {
        return None;
    }
    let [field, collection, value_method, text_method, rest @ ..] = args else { return None };
    let field_sym = field_symbol(Some(field))?;
    let field_str = field_sym.as_str();
    let text_method = field_symbol(Some(text_method))?;
    let value_method = field_symbol(Some(value_method))?;
    let by_id = value_method.as_str() == "id";
    let given = rest.iter().find_map(|options| match &*options.node {
        ExprNode::Hash { entries, .. } => entries.iter().rev().find(|(k, _)| field_symbol(Some(k)).is_some_and(|k| k.as_str() == "checked")).map(|(_, v)| v.clone()),
        _ => None,
    });
    let include_hidden = !rest.iter().any(|o| match &*o.node {
        ExprNode::Hash { entries, .. } => entries.iter().any(|(k, v)| field_symbol(Some(k)).is_some_and(|k| k.as_str() == "include_hidden") && matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: false } })),
        _ => false,
    });
    let id = super::field_id(&binding.id_prefix, &binding.model_name, field_str);
    let name = if binding.model_name.is_empty() { format!("{field_str}[]") } else { format!("{}[{field_str}][]", binding.model_name) };
    let var = |n: &str| Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(n) });
    let assign = |n: &str, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: Symbol::from(n) }, value })
    };
    let (item, value, text, current, listed, part) = (
        format!("rh_{field_str}_item"),
        format!("rh_{field_str}_value"),
        format!("rh_{field_str}_text"),
        format!("rh_{field_str}_current"),
        format!("rh_{field_str}_checked"),
        format!("rh_{field_str}_part"),
    );

    let mut out = Vec::new();
    if include_hidden {
        let autocomplete = if ctx.hidden_autocomplete { " autocomplete=\"off\"" } else { "" };
        out.push(accumulator_append_call(lit_str(format!("<input type=\"hidden\" name=\"{name}\" value=\"\"{autocomplete} />")), ctx));
    }
    // Rails' `CheckBox#checked?` over the record's value: an Array (the
    // `_ids` reader) answers by `include?`, nil by false. Read as
    // `Tags::Base#value` reads it, `object.public_send(method)`: the field
    // is a reader (`comment_ids`), not a stored attribute.
    let record_value = if binding.valueless() {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
    } else {
        send(Some(var(binding.record_var.as_str())), field_str, vec![], None, false)
    };
    let nil = || Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
    let choose = |cond: Expr, then_branch: Expr, else_branch: Expr| Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch, else_branch });
    let is_list = |name: &str| send(Some(var(name)), "is_a?", vec![Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Array")] })], None, true);
    // Rails asks the record only where `checked:` is nil.
    let given = given.filter(|given| !matches!(&*given.node, ExprNode::Lit { value: Literal::Nil }));
    let record_value = match &given {
        Some(given) => {
            out.push(assign(&listed, given.clone()));
            choose(send(Some(var(&listed)), "nil?", vec![], None, false), record_value, nil())
        }
        None => record_value,
    };
    out.push(assign(&current, record_value));
    let checked = Expr::new(Span::synthetic(), ExprNode::BoolOp {
        op: crate::expr::BoolOpKind::And,
        surface: Default::default(),
        left: send(Some(send(Some(var(&current)), "nil?", vec![], None, false)), "!", vec![], None, false),
        right: if by_id && given.is_none() && !ctx.scalar_columns.get(binding.metadata_class(ctx).unwrap_or("")).is_some_and(|s| s.contains(field_str)) {
            send(Some(var(&current)), "include?", vec![var(&value)], None, false)
        } else {
            // `Tags::CheckBox#input_checked?`, by what the record's value is.
            let class = binding.metadata_class(ctx).unwrap_or("");
            let has = |readers: &crate::det::HashMap<String, crate::det::HashSet<String>>| readers.get(class).is_some_and(|names| names.contains(field_str));
            let one = if has(&ctx.bool_readers) {
                send(Some(var(&current)), "==", vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } })], None, false)
            } else if has(&ctx.int_readers) {
                send(Some(to_s(var(&current))), "==", vec![to_s(var(&value))], None, false)
            } else {
                send(Some(var(&current)), "==", vec![var(&value)], None, false)
            };
            choose(is_list(&current), send(Some(var(&current)), "include?", vec![var(&value)], None, false), one)
        },
    });
    let checked = match &given {
        None => checked,
        Some(_) => {
            let text = send(Some(var(&value)), "to_s", vec![], None, false);
            let each = Expr::new(Span::synthetic(), ExprNode::Lambda {
                extra_params: Vec::new(),
                rest_param: None,
                params: vec![Symbol::from("rh_one")],
                block_param: None,
                block_locals: Vec::new(),
                body: send(Some(send(Some(var("rh_one")), "to_s", vec![], None, false)), "==", vec![text.clone()], None, false),
                block_style: crate::expr::BlockStyle::Brace,
            });
            let one = send(Some(send(Some(var(&listed)), "to_s", vec![], None, false)), "==", vec![text], None, false);
            let among = choose(is_list(&listed), send(Some(var(&listed)), "any?", vec![], Some(each), false), one);
            choose(send(Some(var(&listed)), "nil?", vec![], None, false), checked, among)
        }
    };
    // An id is never nil and always leaves a part of the box's own; another value may do neither.
    let own_part = |parts: &mut Vec<InterpPart>| {
        if by_id {
            parts.push(InterpPart::Text { value: "_".to_string() });
            parts.push(id_value_part(&var(&value)));
        } else {
            parts.push(InterpPart::Expr { expr: var(&part) });
        }
    };
    let named = |opts: &[(Expr, Expr)], name: &str| opts.iter().any(|(k, _)| field_symbol(Some(k)).is_some_and(|k| k.as_str() == name));
    let errors = collection_errors_flag(binding, &field_sym, ctx);
    let box_with = |opts: &[(Expr, Expr)]| {
    let mut parts = vec![InterpPart::Text { value: "<input type=\"checkbox\"".to_string() }];
    append_attr_parts(&mut parts, opts);
    if by_id {
        parts.extend([
            InterpPart::Text { value: " value=\"".to_string() },
            InterpPart::Expr { expr: view_helpers_call("html_escape", vec![to_s(var(&value))]) },
            InterpPart::Text { value: "\"".to_string() },
        ]);
    } else {
        parts.push(InterpPart::Expr { expr: view_helpers_call("value_attr", vec![var(&value)]) });
    }
    parts.push(
        InterpPart::Expr {
            expr: Expr::new(Span::synthetic(), ExprNode::If {
                cond: checked.clone(),
                then_branch: lit_str(" checked=\"checked\"".to_string()),
                else_branch: lit_str(String::new()),
            }),
        },
    );
    if !named(opts, "name") {
        parts.push(InterpPart::Text { value: format!(" name=\"{name}\"") });
    }
    if !named(opts, "id") {
        parts.push(InterpPart::Text { value: format!(" id=\"{id}") });
        own_part(&mut parts);
        parts.push(InterpPart::Text { value: "\"".to_string() });
    }
    parts.push(InterpPart::Text { value: " />".to_string() });
    let check_box = string_interp(parts);
    // Rails' `field_error_proc` wraps each box (its `Tags::CheckBox` names
    // the field) while the record has errors on it; the label names the
    // item's sanitized attribute (`comment_ids_5`), and the hidden input is
    // exempt, so neither is wrapped.
    match &errors {
        Some((flag, _)) => {
            let when = |text: &str| InterpPart::Expr {
                expr: Expr::new(Span::synthetic(), ExprNode::If {
                    cond: var(flag),
                    then_branch: lit_str(text.to_string()),
                    else_branch: lit_str(String::new()),
                }),
            };
            if ctx.i18n.field_error_proc_compiled() {
                through_own_proc(check_box, &Symbol::from(flag.as_str()))
            } else {
                string_interp(vec![
                    when("<div class=\"field_with_errors\">"),
                    InterpPart::Expr { expr: check_box },
                    when("</div>"),
                ])
            }
        }
        None => check_box,
    }
    };
    let label_with = |opts: &[(Expr, Expr)]| {
        let mut parts = vec![InterpPart::Text { value: "<label".to_string() }];
        append_attr_parts(&mut parts, opts);
        if !named(opts, "for") {
            parts.push(InterpPart::Text { value: format!(" for=\"{id}") });
            own_part(&mut parts);
            parts.push(InterpPart::Text { value: "\"".to_string() });
        }
        parts.push(InterpPart::Text { value: ">".to_string() });
        parts.push(InterpPart::Expr { expr: view_helpers_call("html_escape", vec![to_s(var(&text))]) });
        parts.push(InterpPart::Text { value: "</label>".to_string() });
        string_interp(parts)
    };
    if let Some((_, assign_flag)) = &errors {
        out.push(assign_flag.clone());
    }
    let mut per_item = vec![
        assign(&value, send(Some(var(&item)), value_method.as_str(), vec![], None, false)),
        assign(&text, send(Some(var(&item)), text_method.as_str(), vec![], None, false)),
    ];
    if !by_id {
        let dom = view_helpers_call("sanitized_id_value", vec![to_s(var(&value))]);
        per_item.push(assign(&part, dom));
        let dashed = string_interp(vec![InterpPart::Text { value: "_".to_string() }, InterpPart::Expr { expr: var(&part) }]);
        per_item.push(assign(&part, choose(send(Some(var(&part)), "empty?", vec![], None, false), lit_str(String::new()), dashed)));
    }
    match block {
        None => {
            per_item.push(accumulator_append_call(box_with(&[]), ctx));
            per_item.push(accumulator_append_call(label_with(&[]), ctx));
        }
        Some(block) => {
            let ExprNode::Lambda { params, body, .. } = &*block.node else { return None };
            let builder = params.first()?;
            // The builder's answers, written where the template reads
            // them: its elements as markup Rails marks html-safe, its
            // text and value as the plain values `<%= %>` escapes.
            fn substitute(e: &mut Expr, builder: &Symbol, with: &dyn Fn(&str, &[(Expr, Expr)]) -> Option<Expr>) {
                if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node
                    && matches!(&*r.node, ExprNode::Var { name, .. } if name == builder)
                {
                    let mut opts = match args.first().map(|options| &*options.node) {
                        Some(ExprNode::Hash { entries, .. }) => entries.clone(),
                        _ => Vec::new(),
                    };
                    opts.iter_mut().for_each(|(_, v)| substitute(v, builder, with));
                    let Some(replacement) = with(method.as_str(), &opts) else { return };
                    *e = replacement;
                    return;
                }
                e.node.for_each_child_mut(&mut |c| substitute(c, builder, with));
            }
            let raw = |markup: &Expr| send(None, "raw", vec![markup.clone()], None, false);
            let mut body = body.clone();
            substitute(&mut body, builder, &|method, opts| match method {
                "check_box" | "checkbox" => Some(raw(&box_with(opts))),
                "label" => Some(raw(&label_with(opts))),
                "text" => Some(var(&text)),
                "value" => Some(var(&value)),
                "object" => Some(var(&item)),
                _ => None,
            });
            // The generated `each` owns the block's `next` and `break`, as the template's block did.
            let inner = ViewCtx { in_kept_block: true, ..ctx.with_locals([item.clone(), value.clone(), text.clone(), current.clone(), listed.clone(), part.clone()]) };
            per_item.extend(walk_body(&body, &inner));
        }
    }
    let lambda = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: vec![Symbol::from(item.as_str())],
            block_param: None,
            block_locals: Vec::new(),
            body: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: per_item }),
            block_style: crate::expr::BlockStyle::Do,
        },
    );
    out.push(send(Some(collection.clone()), "each", Vec::new(), Some(lambda), false));
    Some(out)
}

/// Around a `selected:` read at render, in the choices `emit_collection_select` hands on: a list or nil is told apart there.
const GIVEN_SELECTION: &str = "rh_given_selection";
/// `(selected, disabled, whether disabled is a list)` where a select's choices name both.
const MARKED_OPTIONS: &str = "rh_marked_options";

/// `form.collection_select :winner_id, users, :id, :name, options,
/// html_options` as Rails' `Tags::CollectionSelect` renders it: a
/// `select` whose options are `options_from_collection_for_select(users,
/// :id, :name, selected)`, `selected` being the `selected:` option when
/// given and the record's value otherwise. The value and text methods
/// must be literals (`analyze::diagnostics` refuses others), which is
/// what lets each option read them by name.
///
/// `grouped`: `grouped_collection_select`, whose group and label methods come ahead of those two.
fn emit_collection_select(
    args: &[Expr],
    grouped: bool,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let declined = || vec![accumulator_append_call(lit_str(String::new()), ctx)];
    if crate::lower::view::collection_select_refusal(args, grouped).is_some() {
        return declined();
    }
    let methods = if grouped { 4 } else { 2 };
    let (field, collection) = (&args[0], &args[1]);
    // The HTML attributes follow the options in `opts`: a `selected:` among them is an attribute of the select.
    let optioned = match args.get(2 + methods).map(|options| &*options.node) {
        Some(ExprNode::Hash { entries, .. }) => entries.len().min(opts.len()),
        _ => 0,
    };
    let Some(field_sym) = field_symbol(Some(field)) else { return declined() };
    let is_key = |k: &Expr, name: &str| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name);
    // Rails' `select_content_tag`: `options.fetch(:selected) { value }`, the
    // record's value read as `Tags::Base#value` reads it, through its
    // reader. One read, written to a local: each option compares against
    // it, and so does the prompt's "only while blank".
    let given = opts[..optioned].iter().find(|(k, _)| is_key(k, "selected")).map(|(_, v)| v.clone());
    // Not compared as one text where the caller gives it: Rails selects each of a list, and nothing for nil.
    let given_literal = given.clone().filter(|v| matches!(&*v.node, ExprNode::Lit { .. }));
    let is_given = given.is_some();
    let selection = given
        .unwrap_or_else(|| {
            if binding.valueless() {
                Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
            } else {
                let record = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: binding.record_var.clone() });
                send(Some(record), field_sym.as_str(), vec![], None, false)
            }
        });
    let local = Symbol::from(format!("rh_{}_selected", field_sym.as_str()));
    let local_var = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: local.clone() });
    let bind = Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: local }, value: selection },
    );
    let opts: Vec<(Expr, Expr)> =
        opts.iter().enumerate().filter(|(i, (k, _))| *i >= optioned || !is_key(k, "selected")).map(|(_, opt)| opt.clone()).collect();
    let helper = if grouped { "option_groups_from_collection_for_select" } else { "options_from_collection_for_select" };
    let mut read = vec![collection.clone()];
    read.extend_from_slice(&args[2..2 + methods]);
    read.push(match given_literal {
        Some(literal) => literal,
        None if is_given => send(None, GIVEN_SELECTION, vec![local_var.clone()], None, true),
        None => local_var.clone(),
    });
    let choices = send(None, helper, read, None, false);
    let mut out = vec![bind];
    out.extend(emit_select_reading(Some(field), Some(&choices), &opts, binding, ctx, Some(local_var)));
    out
}

/// `collection_select :search, :shelf_id, …` outside a form: the builder's field, over `@search` where the page has one.
pub(super) fn emit_formless_collection_select(span: Span, args: &[Expr], ctx: &ViewCtx) -> Vec<Expr> {
    let refuse = |why: &str| {
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(span, None, Symbol::from("collection_select"), format!("`collection_select`: {why}")));
        vec![accumulator_append_call(lit_str(String::new()), ctx)]
    };
    let Some((object, rest)) = args.split_first() else { return refuse("it needs the object's name") };
    let mut rest = rest.to_vec();
    let mut record = None;
    if let Some(ExprNode::Hash { entries, .. }) = rest.get_mut(4).map(|options| &mut *options.node) {
        entries.retain(|(k, v)| {
            let marked = matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == crate::ingest::formless_fields::RECORD);
            if marked {
                record = Some(v.clone());
            }
            !marked
        });
    }
    let name = field_symbol(Some(object)).map(|name| name.as_str().to_string()).unwrap_or_default();
    // Rails takes `"search[]"` apart and numbers it by the record.
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return refuse("the object's name must be written out, without brackets");
    }
    if let Some(why) = crate::lower::view::collection_select_refusal(&rest, false) {
        return refuse(why);
    }
    let record_var = Symbol::from(format!("rh_{name}_record"));
    let field = |recordless: bool| {
        let binding = FormBuilderBinding {
            form_param: name.clone(),
            model_name: name.clone(),
            model_class: record.as_ref().and_then(|record| super::form_with::form_model_class(record, &name, ctx)),
            record_var: record_var.clone(),
            form_method_var: Symbol::from(format!("rh_{name}_method")),
            id_prefix: String::new(),
            id_prefix_expr: None,
            recordless,
            may_be_falsy: false,
            overridden: Default::default(),
            builder: None,
            child_counters: Default::default(),
        };
        emit_form_builder_inline(&binding, FormBuilderMethod::CollectionSelect, &rest, ctx)
    };
    let Some(record) = &record else { return field(true) };
    let var = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: record_var.clone() });
    let block = |exprs: Vec<Expr>| Expr::new(Span::synthetic(), ExprNode::Seq { exprs });
    vec![
        Expr::new(Span::synthetic(), ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: record_var.clone() }, value: record.clone() }),
        Expr::new(Span::synthetic(), ExprNode::If {
            cond: send(Some(var), "nil?", vec![], None, false),
            then_branch: block(field(true)),
            else_branch: block(field(false)),
        }),
    ]
}

/// Whether the app's own `field_error_proc` is one the analysis refuses.
fn leaves_field_errors(ctx: &ViewCtx) -> bool {
    ctx.i18n.field_error_proc().is_some() && !ctx.i18n.field_error_proc_compiled()
}

/// `tag`'s markup, given to the app's own `field_error_proc` where `flag` says its field has errors.
fn through_own_proc(tag: Expr, flag: &Symbol) -> Expr {
    use crate::ingest::field_error_proc::{METHOD, MODULE};
    let var = |name: &Symbol| Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: name.clone() });
    // Held once: the tag's values are read whether or not the proc runs.
    let held = Symbol::from(format!("{}_tag", flag.as_str()));
    let hold = Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: held.clone() }, value: tag },
    );
    let module = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from(MODULE)] });
    let mut chosen = Expr::new(
        Span::synthetic(),
        ExprNode::If { cond: var(flag), then_branch: send(Some(module), METHOD, vec![var(&held)], None, true), else_branch: var(&held) },
    );
    chosen.ty = Some(crate::ty::Ty::Str);
    let mut whole = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![hold, chosen] });
    whole.ty = Some(crate::ty::Ty::Str);
    whole
}

/// `!record.nil? && read`.
fn where_there_is(record: &Symbol, read: Expr) -> Expr {
    let record = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: record.clone() });
    let there = send(Some(send(Some(record), "nil?", vec![], None, false)), "!", vec![], None, false);
    Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: Default::default(), left: there, right: read })
}

/// Whether a field of `kind` is wrapped, by Rails' default proc, where its record has errors on it.
fn shows_errors(kind: FormBuilderMethod, binding: &FormBuilderBinding, ctx: &ViewCtx) -> bool {
    kind.wraps_field_errors()
        && !binding.recordless
        && binding.metadata_class(ctx).is_some_and(|class| ctx.i18n.has_errors_for(class))
        && !leaves_field_errors(ctx)
        && !ctx.i18n.field_error_proc_compiled()
}

/// Rails' default `field_error_proc`: a control whose field has errors
/// renders inside `<div class="field_with_errors">`, decided per render.
fn wrap_field_errors(
    mut out: Vec<Expr>,
    kind: FormBuilderMethod,
    field: Option<&Expr>,
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    if !kind.wraps_field_errors() || binding.recordless || !binding.metadata_class(ctx).is_some_and(|class| ctx.i18n.has_errors_for(class)) || leaves_field_errors(ctx) {
        return out;
    }
    let Some(field_sym) = field_symbol(field) else { return out };
    // The check box's unchecked-value companion stays outside the wrapper, as Rails renders it
    let first = match kind {
        FormBuilderMethod::CheckBox => usize::from(out.len() > 1),
        // Nor the empty one of a multiple file field, nor the locals either is written with.
        FormBuilderMethod::FileField => out.len().saturating_sub(1),
        _ => 0,
    };
    // Not a leading underscore: Elixir warns on reading such a variable, and its lanes treat warnings as errors
    let flag = Symbol::from(format!("rh_{}_{}_errors", binding.form_param, field_sym.as_str()));
    let record = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: binding.record_var.clone() });
    let check = crate::lower::errors_index::has_errors_on(Some(record.clone()), field_sym.as_str(), Span::synthetic());
    let value = if binding.may_be_falsy {
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: record,
                then_branch: check,
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } }),
            },
        )
    } else {
        check
    };
    let has_errors = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: VarId(0), name: flag.clone() },
            value,
        },
    );
    let when_errors = |text: &str| {
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: flag.clone() }),
                then_branch: accumulator_append_call(lit_str(text.to_string()), ctx),
                else_branch: super::nil_lit(),
            },
        )
    };
    if ctx.i18n.field_error_proc_compiled() {
        fn appended(statement: &mut Expr, flag: &Symbol) {
            if statement.hint() == &Some(crate::expr::IrHint::StringBuilderAppend) {
                if let ExprNode::Send { args, .. } = &mut *statement.node {
                    args.iter_mut().for_each(|tag| *tag = through_own_proc(tag.clone(), flag));
                }
            } else if let ExprNode::If { then_branch, .. } = &mut *statement.node {
                appended(then_branch, flag);
            }
        }
        // The tag itself is written last. A select's hidden companion goes to the proc too, and the hidden input ahead of
        // a check box or a file field does not.
        let from = if kind == FormBuilderMethod::Select { 0 } else { out.len().saturating_sub(1) };
        out[from..].iter_mut().for_each(|statement| appended(statement, &flag));
        out.insert(0, has_errors);
        return out;
    }
    // Not one wrapper around the select's writes: Rails wraps each tag named for the field, so a multiple select's
    // hidden companion gets its own `field_with_errors`, and the locals and option setup ahead of them get none.
    if kind == FormBuilderMethod::Select {
        // A companion `include_hidden:` can drop at render time is wrapped inside its condition, so a dropped one leaves no wrapper.
        for stmt in out.iter_mut() {
            if let ExprNode::If { then_branch, .. } = &mut *stmt.node {
                if then_branch.hint() == &Some(crate::expr::IrHint::StringBuilderAppend) {
                    let append = then_branch.clone();
                    *then_branch = Expr::new(Span::synthetic(), ExprNode::Seq {
                        exprs: vec![when_errors("<div class=\"field_with_errors\">"), append, when_errors("</div>")],
                    });
                }
            }
        }
        let appends: Vec<usize> = (0..out.len())
            .filter(|&i| out[i].hint() == &Some(crate::expr::IrHint::StringBuilderAppend))
            .collect();
        for &i in appends.iter().rev() {
            out.insert(i + 1, when_errors("</div>"));
            out.insert(i, when_errors("<div class=\"field_with_errors\">"));
        }
        out.insert(0, has_errors);
        return out;
    }
    out.insert(first, when_errors("<div class=\"field_with_errors\">"));
    out.insert(first, has_errors);
    out.push(when_errors("</div>"));
    out
}

/// `<input name="user[f]" type="hidden" value="0" autocomplete="off">
/// <input type="checkbox" value="1" name="user[f]" id="user_f"[ checked]>`
/// — Rails' check_box pair (the hidden shadow makes an unchecked box
/// POST "0"). The checked attr is value-dependent, so it goes through
/// the runtime `checked_box_attr` (CRuby overlay; truthy-and-not-zero).
fn emit_check_box(
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    checked_value: Option<&Expr>,
    unchecked_value: Option<&Expr>,
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let model_name = &binding.model_name;
    let field_str = field_sym.as_str();
    let is_lit = |e: &Expr, want: Option<bool>| match (&*e.node, want) {
        (ExprNode::Lit { value: Literal::Bool { value } }, Some(w)) => *value == w,
        (ExprNode::Lit { value: Literal::Nil }, None) => true,
        _ => false,
    };
    // Rails' `hidden_field_for_checkbox`: none for a falsy unchecked value or `include_hidden: false`, and it takes
    // the box's `disabled` and `form` beside its name.
    let hidden_flag = opt_value(opts, "include_hidden");
    let include_hidden = !hidden_flag.as_ref().is_some_and(|v| is_lit(v, Some(false)) || is_lit(v, None))
        && !unchecked_value.is_some_and(|v| is_lit(v, None) || is_lit(v, Some(false)));
    // `options.delete("include_hidden") { true }` read at render when it is no literal.
    let hidden_when = hidden_flag.filter(|v| !matches!(&*v.node, ExprNode::Lit { .. }));
    let carried: Vec<(Expr, Expr)> = opts
        .iter()
        .filter(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
            if matches!(value.as_str(), "disabled" | "form")))
        .cloned()
        .collect();
    // Rails names the boxes of a `multiple: true` field `field[]` and tells their ids apart by the value.
    let multiple = opt_value(opts, "multiple").is_some_and(|v| is_lit(&v, Some(true)));
    let suffix = if multiple { "[]" } else { "" };
    let name = if model_name.is_empty() { format!("{field_str}{suffix}") } else { format!("{model_name}[{field_str}]{suffix}") };
    let mut hidden_parts = Vec::new();
    match opt_value(opts, "name") {
        Some(given) => {
            hidden_parts.push(InterpPart::Text { value: "<input".to_string() });
            append_attr_parts(&mut hidden_parts, &[(lit_sym(Symbol::from("name")), given)]);
        }
        None => hidden_parts.push(InterpPart::Text { value: format!("<input name=\"{name}\"") }),
    }
    append_attr_parts(&mut hidden_parts, &carried);
    let unchecked = unchecked_value.map(check_box_value).unwrap_or_else(|| lit_str("0".to_string()));
    append_attr_parts(&mut hidden_parts, &[(lit_sym(Symbol::from("type")), lit_str("hidden".to_string())), (lit_sym(Symbol::from("value")), unchecked)]);
    // The unchecked-value companion carries no `autocomplete` attribute unless the app's defaults add it.
    let autocomplete = if ctx.hidden_autocomplete { " autocomplete=\"off\"" } else { "" };
    hidden_parts.push(InterpPart::Text { value: format!("{autocomplete} />") });
    let hidden = string_interp(hidden_parts);
    let checked_str = checked_value.and_then(|v| match &*v.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
        _ => None,
    });
    let given_checked = opt_value(opts, "checked");
    // `checked:` and `include_hidden:` are behavior, not attributes: Rails deletes both from the options.
    let opts: Vec<(Expr, Expr)> = opts
        .iter()
        .filter(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
            if matches!(value.as_str(), "checked" | "include_hidden") || multiple && value.as_str() == "multiple"))
        .cloned()
        .collect();
    // Read once into a local where it renders: Rails holds one `@checked_value` for the value and the checked test.
    let checked_value_local = checked_value
        .filter(|v| !matches!(&*v.node, ExprNode::Lit { .. } | ExprNode::Hash { .. }))
        .map(|given| {
            let name = Symbol::from(format!("rh_checked_value_{field_str}"));
            let bind = Expr::new(Span::synthetic(), ExprNode::Assign {
                target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() },
                value: given.clone(),
            });
            (bind, Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name }))
        });
    let checked_value_read = checked_value_local.as_ref().map(|(_, read)| read.clone());
    let checked_value = checked_value_read.as_ref().or(checked_value);
    let value = checked_value.map(check_box_value).unwrap_or_else(|| lit_str("1".to_string()));
    // Not after the caller's: `CheckBox#render` assigns `type` and `value` over theirs, where they stood.
    let opts = &assign_opt(&assign_opt(&opts, "type", lit_str("checkbox".to_string())), "value", value);
    let mut parts = vec![InterpPart::Text { value: "<input".to_string() }];
    // Inside the input, not a statement before it: the error wrapper is placed by the outputs' positions.
    if let Some((bind, _)) = checked_value_local {
        parts.push(InterpPart::Expr { expr: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![bind, lit_str(String::new())] }) });
    }
    append_attr_parts(&mut parts, opts);
    // Checked state, typed instead of the runtime `checked_box_attr`
    // seam (an untyped truthiness walk, CRuby-overlay-only). A PROVABLE
    // bool reader (Boolean column / bool typed_store attr / `attribute
    // :x, :boolean`) reduces to a plain ternary on the reader send —
    // the reader is guaranteed synthesized. Anything else reads via the
    // `[]` indexer, which returns nil for names the model doesn't
    // carry: lobsters' `f.check_box :i_am_sure` binds a User attribute
    // that exists NOWHERE (it's only ever read back as a param), and a
    // bare reader send raised NoMethodError mid-replay — the indexer
    // renders it unchecked, byte-identical to the old seam. The
    // fallback test is Rails-truthful over the realistic value space
    // via to_s (nil / "0" / false stay unchecked; "1" / true check).
    let checked = lit_str(" checked=\"checked\"".to_string());
    let is_bool_reader = ctx
        .bool_readers
        .get(binding.metadata_class(ctx).unwrap_or(""))
        .is_some_and(|s| s.contains(field_str));
    // Rails' `input_checked?`: a `checked:` option decides, `true` or `"checked"`, whatever the record holds.
    let checked_expr = if let Some(given) = given_checked {
        // Read once into a local: the option may be a query, and Rails evaluates it once.
        let local = Symbol::from(format!("rh_checked_{field_str}"));
        let read = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: local.clone() });
        let eq = |rhs: Expr| send(Some(read()), "==", vec![rhs], None, false);
        let bind = Expr::new(Span::synthetic(), ExprNode::Assign {
            target: crate::expr::LValue::Var { id: VarId(0), name: local.clone() },
            value: given,
        });
        let test = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: Expr::new(Span::synthetic(), ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::Or,
                    surface: crate::expr::BoolOpSurface::Symbol,
                    left: eq(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } })),
                    right: eq(lit_str("checked".to_string())),
                }),
                then_branch: checked,
                else_branch: lit_str(String::new()),
            },
        );
        Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![bind, test] })
    } else if is_bool_reader {
        let record_ref = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: VarId(0), name: binding.record_var.clone() },
        );
        let reader = send(Some(record_ref), field_str, Vec::new(), None, false);
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: reader,
                then_branch: checked,
                else_branch: lit_str(String::new()),
            },
        )
    } else if multiple && !binding.valueless() {
        let current = Symbol::from(format!("rh_checked_in_{field_str}"));
        let read = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: current.clone() });
        let bind = Expr::new(Span::synthetic(), ExprNode::Assign {
            target: crate::expr::LValue::Var { id: VarId(0), name: current.clone() },
            value: listed_value_read(binding, field_sym.clone(), ctx),
        });
        let given = checked_value.cloned().unwrap_or_else(|| lit_str("1".to_string()));
        let array = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Array")] });
        let held = Expr::new(Span::synthetic(), ExprNode::If {
            cond: send(Some(read()), "is_a?", vec![array], None, false),
            then_branch: send(Some(read()), "include?", vec![given.clone()], None, false),
            else_branch: send(Some(to_s(read())), "==", vec![to_s(given)], None, false),
        });
        let test = Expr::new(Span::synthetic(), ExprNode::If { cond: held, then_branch: checked, else_branch: lit_str(String::new()) });
        Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![bind, test] })
    } else {
        let value_read = field_value_read(binding, field_sym.clone(), ctx);
        let is_int_reader = ctx
            .int_readers
            .get(binding.metadata_class(ctx).unwrap_or(""))
            .is_some_and(|s| s.contains(field_str));
        let eq = |s: &str| {
            send(
                Some(to_s(value_read.clone())),
                "==",
                vec![lit_str(s.to_string())],
                None,
                false,
            )
        };
        let cond = match (checked_str.as_deref(), checked_value) {
            // Rails' `checked?` takes an Integer's `to_i` against the checked value's, so `"01"` checks a 1; nil never does.
            (_, given) if is_int_reader && !given.is_some_and(|g| matches!(&*g.node, ExprNode::Hash { .. })) => {
                let want = given.cloned().unwrap_or_else(|| lit_str("1".to_string()));
                Expr::new(Span::synthetic(), ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::And,
                    surface: crate::expr::BoolOpSurface::Symbol,
                    left: send(Some(send(Some(value_read.clone()), "nil?", vec![], None, false)), "!", vec![], None, false),
                    right: send(
                        Some(send(Some(value_read.clone()), "to_i", vec![], None, false)),
                        "==",
                        vec![send(Some(want), "to_i", vec![], None, false)],
                        None,
                        false,
                    ),
                })
            }
            (Some(custom), _) if custom != "1" => eq(custom),
            // A checked value known only at render is compared as it renders, not as the default "1".
            (None, Some(given)) if !matches!(&*given.node, ExprNode::Hash { .. }) => {
                send(Some(to_s(value_read.clone())), "==", vec![to_s(given.clone())], None, false)
            }
            _ => Expr::new(
                Span::synthetic(),
                ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::Or,
                    surface: crate::expr::BoolOpSurface::Symbol,
                    left: eq("1"),
                    right: eq("true"),
                },
            ),
        };
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond,
                then_branch: checked,
                else_branch: lit_str(String::new()),
            },
        )
    };
    parts.push(InterpPart::Expr { expr: checked_expr });
    if multiple {
        if !opts_have_key(opts, "name") {
            parts.push(InterpPart::Text { value: format!(" name=\"{name}\"") });
        }
        if !opts_have_key(opts, "id") {
            push_id_prefix_open(&mut parts, "id", binding, field_str);
            parts.push(InterpPart::Text { value: "_".to_string() });
            parts.push(id_value_part(&checked_value.cloned().unwrap_or_else(|| lit_str("1".to_string()))));
            parts.push(InterpPart::Text { value: "\"".to_string() });
        }
        parts.push(InterpPart::Text { value: " />".to_string() });
    } else {
        let name_id = name_id_attrs_for(binding, field_str, opts);
        push_name_id_parts(&mut parts, binding, &name_id, field_str);
        parts.push(InterpPart::Text { value: " />".to_string() });
    }
    let input = accumulator_append_call(string_interp(parts), ctx);
    if !include_hidden {
        return vec![input];
    }
    let hidden = match hidden_when {
        Some(flag) => Expr::new(Span::synthetic(), ExprNode::If {
            cond: flag,
            then_branch: hidden,
            else_branch: lit_str(String::new()),
        }),
        None => hidden,
    };
    vec![accumulator_append_call(hidden, ctx), input]
}

/// The value a `multiple: true` field holds. An association's `tag_ids` is a reader and no attribute, so `[]` finds nil.
fn listed_value_read(binding: &FormBuilderBinding, field: Symbol, ctx: &ViewCtx) -> Expr {
    if binding.valueless() || !field.as_str().ends_with("_ids") {
        return field_value_read(binding, field, ctx);
    }
    let record = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: binding.record_var.clone() });
    send(Some(record), field.as_str(), vec![], None, false)
}

/// The options of a number or range field with `in:` (or `within:`) as the `min` and `max` Rails writes for it. Only a
/// range written out: `rewritten_option` refuses the rest.
pub(super) fn range_bounds(opts: &[(Expr, Expr)]) -> Vec<(Expr, Expr)> {
    let Some(range) = opt_value(opts, "in").or_else(|| opt_value(opts, "within")) else { return opts.to_vec() };
    let (min, max) = match &*range.node {
        ExprNode::Range { begin: Some(begin), end: Some(end), exclusive: false } => (begin.clone(), end.clone()),
        ExprNode::Range { begin: Some(begin), end: Some(end), .. } => {
            let last = match &*end.node {
                ExprNode::Lit { value: Literal::Int { value } } => Expr::new(end.span, ExprNode::Lit { value: Literal::Int { value: value - 1 } }),
                _ => return opts.to_vec(),
            };
            (begin.clone(), last)
        }
        _ => return opts.to_vec(),
    };
    let rest: Vec<(Expr, Expr)> = opts
        .iter()
        .filter(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "in" | "within")))
        .cloned()
        .collect();
    assign_opt(&assign_opt(&rest, "min", min), "max", max)
}

/// What Rails' `sanitized_value` leaves of a value in an id: whitespace and dots an underscore, other marks dropped,
/// lowercase.
fn id_value_part(value: &Expr) -> InterpPart {
    let text = match &*value.node {
        ExprNode::Lit { value: Literal::Str { value } } if value.is_ascii() => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str().is_ascii() => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
        _ => None,
    };
    match text {
        Some(text) => InterpPart::Text {
            value: text
                .chars()
                .filter_map(|c| match c {
                    '.' | ' ' | '\t'..='\r' => Some('_'),
                    '-' | '_' => Some(c),
                    c if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase()),
                    _ => None,
                })
                .collect(),
        },
        None => InterpPart::Expr { expr: view_helpers_call("sanitized_id_value", vec![to_s(value.clone())]) },
    }
}

/// A check box value as Rails' `tag_option` writes it. A Hash literal is written as `safe_join` writes one, its pairs
/// flattened one level and joined by spaces (`aria {describedby: "hint"}`), the nested Hash as Ruby 3.4+ inspects it.
fn check_box_value(v: &Expr) -> Expr {
    if let ExprNode::Hash { entries, .. } = &*v.node
        && let Some(text) = hash_tag_value(entries)
    {
        return lit_str(text);
    }
    v.clone()
}

fn hash_tag_value(entries: &[(Expr, Expr)]) -> Option<String> {
    fn inspect(e: &Expr) -> Option<String> {
        match &*e.node {
            ExprNode::Lit { value: Literal::Str { value } } => Some(format!("{value:?}")),
            ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
            ExprNode::Hash { entries, .. } => {
                let pairs: Option<Vec<String>> = entries
                    .iter()
                    .map(|(k, v)| match &*k.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => Some(format!("{}: {}", value.as_str(), inspect(v)?)),
                        _ => None,
                    })
                    .collect();
                Some(format!("{{{}}}", pairs?.join(", ")))
            }
            _ => None,
        }
    }
    let mut words = Vec::new();
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node else { return None };
        words.push(value.as_str().to_string());
        words.push(match &*v.node {
            ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
            _ => inspect(v)?,
        });
    }
    Some(words.join(" "))
}

/// `<input type="radio" value="V"[ checked] name="user[f]" id="user_f_v">`
/// — checked when the record's value stringifies equal to V (Rails'
/// comparison); goes through the runtime `radio_checked_attr`.
fn emit_radio_button(
    field: Option<&Expr>,
    value: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let (Some(field_sym), Some(value)) = (field_symbol(field), value) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let model_name = &binding.model_name;
    let field_str = field_sym.as_str();
    // `checked:` is checked STATE, not an HTML attribute: `input_checked?` deletes it.
    let attr_opts: Vec<(Expr, Expr)> = opts
        .iter()
        .filter(|(k, _)| {
            !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                if value.as_str() == "checked")
        })
        .cloned()
        .collect();
    // Not after the caller's: `RadioButton#render` assigns `type` and the positional value over theirs.
    let attr_opts = assign_opt(&assign_opt(&attr_opts, "type", lit_str("radio".to_string())), "value", to_s(value.clone()));
    let mut parts = vec![InterpPart::Text { value: "<input".to_string() }];
    append_attr_parts(&mut parts, &attr_opts);
    // Checked state, inline instead of the runtime `radio_checked_attr`
    // seam. An explicit `checked:` opt wins (lobsters' search radios:
    // `checked: @search.what == "stories"` — previously it leaked into
    // the tag as `checked="false"`, which still CHECKS in HTML); the
    // default is Rails' to_s comparison against the `[]` indexer read
    // (nil-safe for names the model doesn't carry — same rationale as
    // check_box's fallback arm; to_s == to_s types on every target).
    let checked = lit_str(" checked=\"checked\"".to_string());
    let explicit_checked = opts.iter().find_map(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
            if value.as_str() == "checked")
        .then(|| v.clone())
    });
    let cond = match explicit_checked {
        Some(c) => c,
        None => {
            let value_read = field_value_read(binding, field_sym.clone(), ctx);
            send(
                Some(to_s(value_read)),
                "==",
                vec![to_s(value.clone())],
                None,
                false,
            )
        }
    };
    parts.push(InterpPart::Expr {
        expr: Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond,
                then_branch: checked,
                else_branch: lit_str(String::new()),
            },
        ),
    });
    // Rails suffixes a radio's id with its VALUE (one input per choice,
    // ids must differ): `edit_user_user_prefers_color_scheme_dark`.
    let name = if model_name.is_empty() { field_str.to_string() } else { format!("{model_name}[{field_str}]") };
    if !opts_have_key(&attr_opts, "name") {
        parts.push(InterpPart::Text { value: format!(" name=\"{name}\"") });
    }
    if !opts_have_key(&attr_opts, "id") {
        parts.push(InterpPart::Text { value: format!(" id=\"{}_", super::field_id(&binding.id_prefix, model_name, field_str)) });
        parts.push(id_value_part(value));
        parts.push(InterpPart::Text { value: "\"".to_string() });
    }
    parts.push(InterpPart::Text { value: " />".to_string() });
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// Unpack a ternary `options` argument to `form.select` whose branches are both
/// Hash literals with Symbol keys (e.g. `(blank ? { include_blank: "None" } : { prompt: "Pick" })`)
/// into per-key conditional entries so `emit_select_reading` preserves dynamic
/// `include_blank:`, `prompt:`, and `selected:` behavior instead of dropping the 3rd arg.
///
/// Only expands keys that `emit_select_reading` handles as select options
/// (`include_blank`, `prompt`, and `selected`) so option-level keys like
/// `disabled: [1]` never leak into `<select>` HTML attributes. When only one
/// branch supplies `selected:`, the other branch falls back to `default_selected`
/// (the record's current field value) rather than `nil`, preserving Rails'
/// distinction between explicit `selected: nil` and an omitted `:selected` key.
fn expand_ternary_select_options(
    expr: &Expr,
    default_selected: Option<&Expr>,
    ctx: &ViewCtx,
) -> Option<(Option<Expr>, Vec<(Expr, Expr)>)> {
    let mut cur = expr;
    while let ExprNode::Seq { exprs } = &*cur.node {
        if exprs.len() == 1 {
            cur = &exprs[0];
        } else {
            return None;
        }
    }
    let ExprNode::If { cond, then_branch, else_branch } = &*cur.node else {
        return None;
    };
    let (
        ExprNode::Hash { entries: then_entries, .. },
        ExprNode::Hash { entries: else_entries, .. },
    ) = (&*then_branch.node, &*else_branch.node)
    else {
        return None;
    };
    let extract = |entries: &[(Expr, Expr)]| -> Option<Vec<(Symbol, Expr)>> {
        let mut out = Vec::new();
        for (k, v) in entries {
            let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node else {
                return None;
            };
            if !matches!(value.as_str(), "include_blank" | "prompt" | "selected") {
                return None;
            }
            out.push((value.clone(), v.clone()));
        }
        Some(out)
    };
    let then_map = extract(then_entries)?;
    let else_map = extract(else_entries)?;
    // Preserve absent `selected:` key semantics: an explicit `selected: nil`
    // overrides the record's current value in `emit_select_reading`, whereas an
    // absent `selected:` key reads the record's value (`default_selected`).
    let then_has_selected = then_map.iter().any(|(k, _)| k.as_str() == "selected");
    let else_has_selected = else_map.iter().any(|(k, _)| k.as_str() == "selected");
    if then_has_selected != else_has_selected && default_selected.is_none() {
        return None;
    }
    let mut keys: Vec<Symbol> = Vec::new();
    for (k, _) in then_map.iter().chain(else_map.iter()) {
        if !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    if keys.is_empty() {
        return None;
    }
    // Preserve branch value evaluation order when both branches evaluate
    // multiple keys: bail out if `else_map` reverses the order of keys present
    // in `then_map` and any branch value is non-trivial.
    let is_pure_val = |v: &Expr| matches!(&*v.node, ExprNode::Lit { .. });
    let mut last_idx: Option<usize> = None;
    let mut order_inverted = false;
    for (k, _) in &else_map {
        if let Some(pos) = keys.iter().position(|x| x == k) {
            if last_idx.is_some_and(|prev| pos < prev) {
                order_inverted = true;
                break;
            }
            last_idx = Some(pos);
        }
    }
    if order_inverted
        && then_map
            .iter()
            .chain(else_map.iter())
            .any(|(_, v)| !is_pure_val(v))
    {
        return None;
    }
    let rewritten_cond = super::predicates::rewrite_predicates_in(
        &super::walker::rewrite_helpers_in_expr(cond, ctx),
        ctx,
    );
    // Snapshot every non-literal condition (including mutable locals and ivars)
    // whenever multiple keys branch on it, so side effects in one key's value
    // cannot flip the branch chosen by a subsequent key.
    let (cond_bind, cond_ref) = if keys.len() > 1
        && !matches!(&*rewritten_cond.node, ExprNode::Lit { .. })
    {
        let name = Symbol::from("rh_select_opts_cond");
        let bind = Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() },
                value: rewritten_cond,
            },
        );
        (
            Some(bind),
            Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name }),
        )
    } else {
        (None, rewritten_cond)
    };
    let nil = || Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
    let expanded = keys
        .into_iter()
        .map(|k| {
            let absent_fallback = || {
                if k.as_str() == "selected" {
                    default_selected.cloned().unwrap_or_else(nil)
                } else {
                    nil()
                }
            };
            let t = then_map
                .iter()
                .rev()
                .find(|(tk, _)| tk == &k)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(&absent_fallback);
            let e = else_map
                .iter()
                .rev()
                .find(|(ek, _)| ek == &k)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(&absent_fallback);
            let val = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: cond_ref.clone(),
                    then_branch: t,
                    else_branch: e,
                },
            );
            (lit_sym(k), val)
        })
        .collect();
    Some((cond_bind, expanded))
}

/// `<select name="user[f]" id="user_f"<opts>><options></select>` —
/// the choices expression (`[["No e-mails", 0], …]`) and the record's
/// current value go to the runtime `select_options_for`, which builds
/// the `<option>` list with the matching one selected.
fn emit_select(
    field: Option<&Expr>,
    choices: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    emit_select_reading(field, choices, opts, binding, ctx, None)
}

/// `emit_select`, its current value `current` when the caller read it
/// (`collection_select`'s effective selection), else the record's field.
fn emit_select_reading(
    field: Option<&Expr>,
    choices: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
    current: Option<Expr>,
) -> Vec<Expr> {
    let (Some(field_sym), Some(choices)) = (field_symbol(field), choices) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field_str = field_sym.as_str();
    // Read once into locals: Rails evaluates `required:`, `disabled:`, `prompt:`,
    // `include_blank:` and `selected:` once, and here each is read by the blank/prompt option,
    // the hidden companion, the select, and every rendered option.
    // Not only those keys: binding them alone would run them ahead of the options written before them.
    let bindable = |k: &Expr, v: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "selected" => {
            !matches!(&*v.node, ExprNode::Lit { .. })
        }
        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "include_blank" => {
            !matches!(&*v.node, ExprNode::Lit { .. } | ExprNode::Var { .. })
        }
        ExprNode::Lit { value: Literal::Sym { .. } } => {
            !matches!(&*v.node, ExprNode::Lit { .. } | ExprNode::Hash { .. } | ExprNode::Array { .. })
        }
        _ => false,
    };
    let needs_binds = opts.iter().any(|(k, v)| {
        bindable(k, v)
            && matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "required" | "disabled" | "prompt" | "selected" | "include_blank"))
    });
    let mut binds: Vec<Expr> = Vec::new();
    let mut key_bind_names: std::collections::HashMap<String, Symbol> = std::collections::HashMap::new();
    let mut used_bind_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let bound_opts: Vec<(Expr, Expr)> = opts
        .iter()
        .map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value: key } } if needs_binds && bindable(k, v) => {
                // HTML attribute keys like `"aria-describedby"` or `"data-action"` contain
                // characters (`-`, `:`) that are not valid inside a Ruby local identifier
                // (`rh_aria-describedby_x` parses as subtraction `rh_aria - describedby_x`).
                // Reuse the same local for repeated identical keys so later assignments win
                // (preserving Ruby Hash semantics), while disambiguating distinct keys that
                // sanitize to the same identifier (e.g. `"aria-label"` vs `"aria_label"`).
                let name = if let Some(existing) = key_bind_names.get(key.as_str()) {
                    existing.clone()
                } else {
                    let safe_key: String = key
                        .as_str()
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
                        .collect();
                    let safe_field: String = field_str
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
                        .collect();
                    let base = format!("rh_{safe_key}_{safe_field}");
                    let mut candidate = base.clone();
                    let mut suffix = 2usize;
                    while !used_bind_names.insert(candidate.clone()) {
                        candidate = format!("{base}_{suffix}");
                        suffix += 1;
                    }
                    let sym = Symbol::from(candidate);
                    key_bind_names.insert(key.as_str().to_string(), sym.clone());
                    sym
                };
                binds.push(Expr::new(Span::synthetic(), ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() },
                    value: v.clone(),
                }));
                (k.clone(), Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name }))
            }
            _ => (k.clone(), v.clone()),
        })
        .collect();
    let opts = bound_opts.as_slice();
    let selected_opt = opts.iter().find_map(|(k, v)| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "selected" => Some(v.clone()),
        _ => None,
    });
    // Where the caller has read the selection (`current`), a `selected:` left here is an HTML attribute.
    let selected_attr = current.is_some();
    let explicit_selected = selected_opt.is_some() && !selected_attr;
    let listed = opt_value(opts, "multiple").is_some_and(|v| matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: true } }));
    let value_read = current.or(selected_opt).unwrap_or_else(|| {
        let read = if listed { listed_value_read } else { field_value_read };
        read(binding, field_sym.clone(), ctx)
    });
    // `include_blank:` is select BEHAVIOR, not an HTML attribute — pull
    // it out before the attr expansion (previously it leaked into the
    // tag as `include_blank="true"`).
    let include_blank = opts.iter().any(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
            if value.as_str() == "include_blank")
            && matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: true } })
    });
    // `include_blank: "Pick one"` is the blank option's text, with no `label` (Rails gives `label=" "` only to `true`).
    let include_blank_text = opts.iter().find_map(|(k, v)| match (&*k.node, &*v.node) {
        (ExprNode::Lit { value: Literal::Sym { value: key } }, ExprNode::Lit { value: Literal::Str { value } })
            if key.as_str() == "include_blank" => Some(value.clone()),
        _ => None,
    });
    // Dynamic `include_blank:` expression (e.g. `include_blank: @default ? "Default" : "None"` or boolean local):
    // evaluated once via `binds` above, then rendered Rails' way (`true` → `label=" "`, truthy → escaped text, falsy → none).
    let include_blank_dynamic = opts.iter().find_map(|(k, v)| match (&*k.node, &*v.node) {
        (ExprNode::Lit { value: Literal::Sym { value: key } }, node)
            if key.as_str() == "include_blank"
                && !matches!(node, ExprNode::Lit { value: Literal::Bool { .. } | Literal::Nil | Literal::Str { .. } }) =>
        {
            Some(v.clone())
        }
        _ => None,
    });
    let required_blank = placeholder_required(opts);
    // `multiple: true` is select BEHAVIOR too: Rails renders
    // ` multiple="multiple"` (not multiple="true") and marks EVERY
    // option whose value the selected ARRAY includes.
    let multiple = opts.iter().any(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
            if value.as_str() == "multiple")
            && matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: true } })
    });
    let attr_opts: Vec<(Expr, Expr)> = opts
        .iter()
        .filter(|(k, _)| {
            !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                if matches!(value.as_str(), "include_blank" | "multiple" | "include_hidden" | "prompt") || value.as_str() == "selected" && !selected_attr)
        })
        .cloned()
        .collect();
    let mut name_id = name_id_attrs_for(binding, field_str, opts);
    // Rails' `Tags::Select` names a `multiple` select `field[]` and writes a hidden empty value of that name ahead of it,
    // so a submit with nothing chosen still sends the field (`include_hidden: false` drops it).
    let opt = |key: &str| {
        opts.iter()
            .find(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key))
            .map(|(_, v)| v.clone())
    };
    let mut multiple_hidden: Option<Expr> = None;
    if multiple {
        // An explicit `name:` is used as written, `[]` and all; only the generated one gains the suffix.
        let name = match (opt("name"), name_id.find(" name=\"")) {
            (Some(given), _) => Some(given),
            (None, Some(start)) => {
                let end = name_id[start + 7..].find('"').map(|i| start + 7 + i).unwrap_or(name_id.len());
                let name = format!("{}[]", &name_id[start + 7..end]);
                name_id = format!("{} name=\"{name}\"{}", &name_id[..start], &name_id[end + 1..]);
                Some(lit_str(name))
            }
            (None, None) => None,
        };
        let include_hidden = opt("include_hidden");
        let dropped = include_hidden
            .as_ref()
            .is_some_and(|v| matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil }));
        if let (Some(name), false) = (name, dropped) {
            // Rails' `tag("input", disabled: html_options["disabled"], name:, type: "hidden", value: "", autocomplete: "off")`.
            let sym = |s: &str| lit_sym(Symbol::from(s));
            let mut hidden_opts: Vec<(Expr, Expr)> = opt("disabled").map(|d| (sym("disabled"), d)).into_iter().collect();
            hidden_opts.push((sym("name"), name));
            hidden_opts.push((sym("type"), lit_str("hidden".to_string())));
            hidden_opts.push((sym("value"), lit_str(String::new())));
            if ctx.hidden_autocomplete {
                hidden_opts.push((sym("autocomplete"), lit_str("off".to_string())));
            }
            let mut hidden = vec![InterpPart::Text { value: "<input".to_string() }];
            append_attr_parts(&mut hidden, &hidden_opts);
            hidden.push(InterpPart::Text { value: " />".to_string() });
            let hidden = Expr::new(Span::synthetic(), ExprNode::StringInterp { parts: hidden });
            let append = accumulator_append_call(hidden, ctx);
            multiple_hidden = Some(match include_hidden {
                Some(flag) if !matches!(&*flag.node, ExprNode::Lit { .. }) => Expr::new(
                    Span::synthetic(),
                    ExprNode::If { cond: flag, then_branch: append, else_branch: super::nil_lit() },
                ),
                _ => append,
            });
        }
    }
    let mut parts: Vec<InterpPart> = Vec::new();
    parts.push(InterpPart::Text { value: "<select".to_string() });
    push_name_id_parts(&mut parts, binding, &name_id, field_str);
    if multiple {
        parts.push(InterpPart::Text { value: " multiple=\"multiple\"".to_string() });
    }
    append_attr_parts(&mut parts, &attr_opts);
    parts.push(InterpPart::Text { value: ">".to_string() });
    // Rails' `add_options`: the prompt first, and only while the record's value is blank; `true` is its default text.
    // A runtime prompt (bound above) is read as Rails reads it: nothing for false or nil, the default text for true.
    let (prompt_text, prompt_flag) = match opt("prompt") {
        None => (None, None),
        Some(v) => match &*v.node {
            ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } } => (None, None),
            ExprNode::Lit { value: Literal::Bool { value: true } } => (Some(lit_str("Please select".to_string())), None),
            ExprNode::Lit { .. } => (Some(to_s(v)), None),
            _ => {
                let is_true = send(Some(v.clone()), "==", vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } })], None, false);
                let text = Expr::new(Span::synthetic(), ExprNode::If {
                    cond: is_true,
                    then_branch: lit_str("Please select".to_string()),
                    else_branch: to_s(v.clone()),
                });
                (Some(text), Some(v))
            }
        },
    };
    let mut blank: Vec<InterpPart> = Vec::new();
    if let Some(text) = prompt_text {
        // Rails' `value.blank?`: an empty Array is blank, where its text `[]` is not.
        // The value's type is not known here yet, so the test is made where it runs.
        let array = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Array")] });
        let blank_value = Expr::new(Span::synthetic(), ExprNode::If {
            cond: send(Some(value_read.clone()), "is_a?", vec![array], None, false),
            then_branch: send(Some(value_read.clone()), "empty?", vec![], None, false),
            else_branch: send(Some(send(Some(to_s(value_read.clone())), "strip", vec![], None, false)), "empty?", vec![], None, false),
        });
        let blank_value = match &prompt_flag {
            None => blank_value,
            Some(flag) => Expr::new(Span::synthetic(), ExprNode::If {
                cond: flag.clone(),
                then_branch: blank_value,
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } }),
            }),
        };
        let option = string_interp(vec![
            InterpPart::Text { value: "<option value=\"\">".to_string() },
            InterpPart::Expr { expr: view_helpers_call("html_escape", vec![text]) },
            InterpPart::Text { value: "</option>".to_string() },
        ]);
        blank.push(InterpPart::Expr {
            expr: Expr::new(Span::synthetic(), ExprNode::If { cond: blank_value, then_branch: option, else_branch: lit_str(String::new()) }),
        });
    }
    if let Some(text) = &include_blank_text {
        blank.push(InterpPart::Text { value: format!("<option value=\"\">{}</option>", html_escape_static(text)) });
    }
    if let Some(val) = &include_blank_dynamic {
        let is_true = send(
            Some(val.clone()),
            "==",
            vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } })],
            None,
            false,
        );
        let text_option = string_interp(vec![
            InterpPart::Text { value: "<option value=\"\">".to_string() },
            InterpPart::Expr { expr: view_helpers_call("html_escape", vec![to_s(val.clone())]) },
            InterpPart::Text { value: "</option>".to_string() },
        ]);
        let truthy_branch = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: is_true,
                then_branch: lit_str("<option value=\"\" label=\" \"></option>".to_string()),
                else_branch: text_option,
            },
        );
        // When a dynamic `include_blank:` evaluates to `nil` (e.g. an omitted
        // ternary branch) on a required single-row select without an active
        // prompt, Rails still inserts the required blank placeholder option.
        let nil_fallback = match placeholder_required_when_blank_nil(opts, prompt_flag.as_ref()) {
            Placeholder::Never => lit_str(String::new()),
            Placeholder::Always => {
                let is_nil = send(Some(val.clone()), "nil?", Vec::new(), None, false);
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: is_nil,
                        then_branch: lit_str("<option value=\"\" label=\" \"></option>".to_string()),
                        else_branch: lit_str(String::new()),
                    },
                )
            }
            Placeholder::When(flag) => {
                let is_nil = send(Some(val.clone()), "nil?", Vec::new(), None, false);
                let both = Expr::new(
                    Span::synthetic(),
                    ExprNode::BoolOp {
                        op: crate::expr::BoolOpKind::And,
                        surface: Default::default(),
                        left: is_nil,
                        right: flag,
                    },
                );
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: both,
                        then_branch: lit_str("<option value=\"\" label=\" \"></option>".to_string()),
                        else_branch: lit_str(String::new()),
                    },
                )
            }
        };
        blank.push(InterpPart::Expr {
            expr: Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: val.clone(),
                    then_branch: truthy_branch,
                    else_branch: nil_fallback,
                },
            ),
        });
    }
    blank.extend(match (include_blank || include_blank_text.is_some() || include_blank_dynamic.is_some(), required_blank) {
        (true, _) if !include_blank => Vec::new(),
        (true, _) | (false, Placeholder::Always) => blank_option_prefix(true),
        // `required: flag`: Rails adds the blank on the renders where the flag holds.
        (false, Placeholder::When(flag)) => vec![InterpPart::Expr {
            expr: Expr::new(Span::synthetic(), ExprNode::If {
                cond: flag,
                then_branch: lit_str("<option value=\"\" label=\" \"></option>".to_string()),
                else_branch: lit_str(String::new()),
            }),
        }],
        (false, Placeholder::Never) => Vec::new(),
    });
    // Rails selects by `Array(value)`: a column holding one value is that one value, not a String searched for the option.
    // An explicit `selected:` option overrides the record column, so scalar-column metadata must not disable array membership.
    let scalar = !explicit_selected
        && ctx.scalar_columns.get(binding.metadata_class(ctx).unwrap_or("")).is_some_and(|s| s.contains(field_str));
    let (setup, options_expr) =
        // An association's ids are Integers, and an option's value is compared as its text.
        match emit_select_options(choices, value_read.clone(), explicit_selected || listed && field_str.ends_with("_ids"), &blank, multiple, scalar, field_str, ctx) {
            Some(pair) => pair,
            // Unclassified choices shape — keep the runtime seam (the
            // CRuby overlay's select_options_for). Honest residue: the
            // strict trees will refuse it, naming the site.
            None => {
                let mut options = blank.clone();
                options.push(InterpPart::Expr {
                    expr: view_helpers_call(
                        "select_options_for",
                        vec![super::walker::rewrite_helpers_in_expr(choices, ctx), value_read],
                    ),
                });
                (Vec::new(), string_interp(options))
            }
        };
    parts.push(InterpPart::Expr { expr: options_expr });
    parts.push(InterpPart::Text { value: "</select>".to_string() });
    // The companion is its own write, ahead of the select: Rails' error wrapper takes the select alone.
    // It follows the setup: the choices are evaluated before the options that decide it.
    let mut out = binds;
    out.extend(setup);
    out.extend(multiple_hidden);
    out.push(accumulator_append_call(string_interp(parts), ctx));
    out
}

/// Rails' `placeholder_required?`: a `required: true` select that is not `multiple`, shows one row and names no
/// `prompt:` or `include_blank:` gets the blank option, so the browser's required check has an empty choice to refuse.
enum Placeholder {
    Never,
    Always,
    When(Expr),
}

fn placeholder_required(opts: &[(Expr, Expr)]) -> Placeholder {
    let value_of = |name: &str| {
        opts.iter().find_map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name => Some(v),
            _ => None,
        })
    };
    let truthy = |v: &Expr| match &*v.node {
        ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
        ExprNode::Lit { value: Literal::Nil } => Some(false),
        ExprNode::Lit { value: Literal::Str { .. } | Literal::Int { .. } | Literal::Sym { .. } } => Some(true),
        _ => None,
    };
    // The other options decide at compile time only when literal: a non-literal one leaves the select as written.
    let inactive = |name: &str| value_of(name).is_none_or(|v| truthy(v) == Some(false));
    // `html_options.fetch("size", 1).to_i == 1`.
    let one_row = value_of("size").is_none_or(|v| match &*v.node {
        ExprNode::Lit { value: Literal::Int { value } } => *value == 1,
        ExprNode::Lit { value: Literal::Str { value } } => {
            value.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u64>() == Ok(1)
        }
        _ => false,
    });
    // `include_blank: false` on a required select raises in Rails; it stays without the blank here.
    let others = inactive("multiple")
        && one_row
        && inactive("prompt")
        && value_of("include_blank").is_none_or(|v| matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }));
    match value_of("required") {
        Some(v) if others => match truthy(v) {
            Some(true) => Placeholder::Always,
            Some(false) => Placeholder::Never,
            None => Placeholder::When(v.clone()),
        },
        _ => Placeholder::Never,
    }
}

/// Runtime companion to `placeholder_required` for a dynamic `include_blank:`
/// option: if `include_blank` evaluates to `nil` at runtime and no `prompt:`
/// is active, a required single-row non-multiple select still gets the blank
/// placeholder option.
fn placeholder_required_when_blank_nil(
    opts: &[(Expr, Expr)],
    dynamic_prompt_flag: Option<&Expr>,
) -> Placeholder {
    let value_of = |name: &str| {
        opts.iter().find_map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name => Some(v),
            _ => None,
        })
    };
    let truthy = |v: &Expr| match &*v.node {
        ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
        ExprNode::Lit { value: Literal::Nil } => Some(false),
        ExprNode::Lit { value: Literal::Str { .. } | Literal::Int { .. } | Literal::Sym { .. } } => Some(true),
        _ => None,
    };
    let inactive = |name: &str| value_of(name).is_none_or(|v| truthy(v) == Some(false));
    let mut conds: Vec<Expr> = Vec::new();
    if let Some(m) = value_of("multiple") {
        match truthy(m) {
            Some(true) => return Placeholder::Never,
            Some(false) => {}
            None => conds.push(send(None, "!", vec![m.clone()], None, false)),
        }
    }
    if let Some(sz) = value_of("size") {
        match &*sz.node {
            ExprNode::Lit { value: Literal::Int { value } } => {
                if *value != 1 {
                    return Placeholder::Never;
                }
            }
            ExprNode::Lit { value: Literal::Str { value } } => {
                if value.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u64>() != Ok(1) {
                    return Placeholder::Never;
                }
            }
            ExprNode::Lit { value: Literal::Nil } => {}
            _ => {
                let is_nil = send(Some(sz.clone()), "nil?", Vec::new(), None, false);
                let to_i = send(Some(sz.clone()), "to_i", Vec::new(), None, false);
                let is_one = send(Some(to_i), "==", vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: 1 } })], None, false);
                conds.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::BoolOp {
                        op: crate::expr::BoolOpKind::Or,
                        surface: Default::default(),
                        left: is_nil,
                        right: is_one,
                    },
                ));
            }
        }
    }
    if !inactive("prompt") {
        if let Some(pf) = dynamic_prompt_flag {
            conds.push(send(None, "!", vec![pf.clone()], None, false));
        } else {
            return Placeholder::Never;
        }
    }
    let Some(req) = value_of("required") else {
        return Placeholder::Never;
    };
    match truthy(req) {
        Some(false) => return Placeholder::Never,
        Some(true) => {}
        None => conds.push(req.clone()),
    }
    match conds.into_iter().reduce(|left, right| {
        Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::And,
                surface: Default::default(),
                left,
                right,
            },
        )
    }) {
        None => Placeholder::Always,
        Some(combined) => Placeholder::When(combined),
    }
}

/// Compile-time select-option rendering — replaces the runtime
/// `select_options_for` seam (a CRuby-overlay `is_a?`-walk over
/// heterogeneous choices, the shape the typed runtime refuses) with
/// per-shape expansion. Returns `(setup_stmts, options_expr)`; `None`
/// falls back to the runtime seam.
///
/// Shapes (the lobsters corpus, all `f.select` args):
/// - literal pair/scalar array (`[["No e-mails", 0], …]`, settings) —
///   fully static options, per-option selected ternary against the
///   record read;
/// - `options_for_select(container[, selected])` — unwrapped; selection
///   comes ONLY from the explicit arg (Rails does not re-select
///   pre-rendered options against the field);
/// - `options_from_collection_for_select(coll, "v", "t"[, selected])` —
///   loop with STATIC reader calls (the method names are literals);
/// - `A + coll.map { |x| [text, {attrs}, value] }` (messages' hat
///   picker) — static prefix + loop over the map source with the
///   lambda's element exprs inlined (pair `[t, v]` and triple with a
///   literal middle attrs-hash both handled);
/// - any other container expr — a FLAT loop (`<option value="#{el}">`)
///   matching the corpus (`@moderators`, `Category.pluck`): every such
///   site holds plain strings.
///
/// Byte-contract: matches the overlay's `select_options_for` — options
/// concatenated (no newline join), `<option[ selected="selected"]
/// value="V"[ attrs]>TEXT</option>`, to_s comparison for selection —
/// which is what the bench replay has locked in for /settings. The
/// include_blank prefix is Rails' `<option value="" label=" ">
/// </option>` shape.
/// Normalize an explicit `selected:` value for option matching (matching Rails'
/// `Array(selected).map(&:to_s)`): `nil` selects nothing, a scalar literal keeps
/// direct `to_s ==` comparison, and any Array or dynamic value is normalized
/// once into an `Array[String]` for membership comparison on both single and
/// multiple selects.
fn normalize_explicit_selected(
    sel: Expr,
    field_str: &str,
    norm_binds: &mut Vec<Expr>,
) -> (Option<Expr>, bool) {
    match &*sel.node {
        ExprNode::Lit { value: Literal::Nil } => (None, false),
        ExprNode::Lit { .. } => (Some(sel), false),
        ExprNode::Array { elements, .. } => {
            let norm_name = Symbol::from(format!("rh_selected_vals_{field_str}"));
            let mapped_arr = Expr::new(
                Span::synthetic(),
                ExprNode::Array {
                    elements: elements.iter().map(|e| to_s(e.clone())).collect(),
                    style: crate::expr::ArrayStyle::Brackets,
                },
            );
            norm_binds.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: norm_name.clone() },
                    value: mapped_arr,
                },
            ));
            (Some(Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: norm_name })), true)
        }
        _ => {
            let norm_name = Symbol::from(format!("rh_selected_vals_{field_str}"));
            let array_const = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Array")] });
            let s_param = Symbol::from("_rh_s");
            let s_var = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: s_param.clone() });
            let map_lambda = Expr::new(
                Span::synthetic(),
                ExprNode::Lambda {
                    extra_params: Vec::new(),
                    rest_param: None,
                    params: vec![s_param],
                    block_param: None,
                    block_locals: Vec::new(),
                    body: to_s(s_var),
                    block_style: crate::expr::BlockStyle::Brace,
                },
            );
            let mapped = send(Some(sel.clone()), "map", Vec::new(), Some(map_lambda), false);
            let single_arr = Expr::new(
                Span::synthetic(),
                ExprNode::Array {
                    elements: vec![to_s(sel.clone())],
                    style: crate::expr::ArrayStyle::Brackets,
                },
            );
            let array_or_single = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: send(Some(sel.clone()), "is_a?", vec![array_const], None, false),
                    then_branch: mapped,
                    else_branch: single_arr,
                },
            );
            let empty_arr = Expr::new(
                Span::synthetic(),
                ExprNode::Array { elements: Vec::new(), style: crate::expr::ArrayStyle::Brackets },
            );
            let normalized = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: send(Some(sel), "nil?", Vec::new(), None, false),
                    then_branch: empty_arr,
                    else_branch: array_or_single,
                },
            );
            norm_binds.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: norm_name.clone() },
                    value: normalized,
                },
            ));
            (Some(Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: norm_name })), true)
        }
    }
}

/// Derive `(selected_expr, membership_mode)` from a helper-owned selection
/// argument (`options_for_select` / `options_from_collection_for_select`),
/// keeping matching mode paired with the helper's own selection so an outer
/// `selected:` option never alters pre-rendered option matching.
fn helper_owned_selection(
    sel: Option<Expr>,
    select_multiple: bool,
    field_str: &str,
    norm_binds: &mut Vec<Expr>,
) -> Option<(Option<Expr>, bool)> {
    if let Some(ExprNode::Hash { entries, .. }) = sel.as_ref().map(|e| &*e.node) {
        return marked_options(entries, field_str, norm_binds);
    }
    Some(match sel {
        None => (None, false),
        Some(e) => match &*e.node {
            ExprNode::Lit { value: Literal::Nil } => (None, false),
            ExprNode::Lit { .. } => (Some(e), false),
            ExprNode::Array { .. } => normalize_explicit_selected(e, field_str, norm_binds),
            ExprNode::Send { recv: None, method, args, .. } if method.as_str() == GIVEN_SELECTION => {
                normalize_explicit_selected(args[0].clone(), field_str, norm_binds)
            }
            _ => (Some(e), select_multiple),
        },
    })
}

/// `options_for_select(list, selected: "a", disabled: ["b"])`. None for what Rails takes besides values, a lambda say.
fn marked_options(entries: &[(Expr, Expr)], field_str: &str, norm_binds: &mut Vec<Expr>) -> Option<(Option<Expr>, bool)> {
    let (mut selected, mut disabled) = (None, None);
    let mut given = Vec::new();
    for (key, value) in entries {
        let called = matches!(&*value.node, ExprNode::Lambda { .. } | ExprNode::MethodRef { .. })
            || matches!(&*value.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if matches!(method.as_str(), "lambda" | "proc"));
        if called {
            return None;
        }
        let key = str_or_sym_lit(key)?;
        // Not the expression itself, which the reads below ask for more than once.
        let value = if matches!(&*value.node, ExprNode::Lit { .. }) {
            value.clone()
        } else {
            let name = Symbol::from(format!("rh_{key}_given_{field_str}"));
            let mut read = Expr::new(value.span, ExprNode::Var { id: VarId(0), name: name.clone() });
            read.ty = value.ty.clone();
            given.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name }, value: value.clone() },
            ));
            read
        };
        match key.as_str() {
            "selected" => selected = Some(value),
            "disabled" => disabled = Some(value),
            _ => return None,
        }
    }
    norm_binds.extend(given);
    let mut read = |value: Option<Expr>, name: String| match value {
        Some(value) => normalize_explicit_selected(value, &name, norm_binds),
        None => (None, false),
    };
    let (selected, listed) = read(selected, field_str.to_string());
    let (disabled, off) = read(disabled, format!("{field_str}_disabled"));
    let Some(disabled) = disabled else { return Some((selected, listed)) };
    let off = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: off } });
    Some((Some(send(None, MARKED_OPTIONS, vec![selected.unwrap_or_else(super::nil_lit), disabled, off], None, true)), listed))
}

fn emit_select_options(
    choices: &Expr,
    field_current: Expr,
    explicit_selected: bool,
    blank: &[InterpPart],
    multiple: bool,
    scalar_current: bool,
    field_str: &str,
    ctx: &ViewCtx,
) -> Option<(Vec<Expr>, Expr)> {
    let mut sel_setup: Vec<Expr> = Vec::new();
    // Unwrap the options_* helpers to (container, selection, membership_mode).
    let (container, selected, multiple): (Expr, Option<Expr>, bool) = match &*choices.node {
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "options_for_select" && !args.is_empty() =>
        {
            let (sel, mult) = helper_owned_selection(args.get(1).cloned(), multiple, field_str, &mut sel_setup)?;
            (args[0].clone(), sel, mult)
        }
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "option_groups_from_collection_for_select" && args.len() >= 5 =>
        {
            let names: Vec<String> = args[1..5].iter().map(str_or_sym_lit).collect::<Option<_>>()?;
            let [group, label, value, text] = names.as_slice() else { return None };
            let (sel, mult) = helper_owned_selection(args.get(5).cloned(), multiple, field_str, &mut sel_setup)?;
            let (setup, expr) = grouped_collection_options(&args[0], [group, label, value, text], sel, blank, mult, field_str, ctx);
            sel_setup.extend(setup);
            return Some((sel_setup, expr));
        }
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str() == "options_from_collection_for_select" && args.len() >= 3 =>
        {
            let (Some(v), Some(t)) = (str_or_sym_lit(&args[1]), str_or_sym_lit(&args[2]))
            else {
                return None;
            };
            let (sel, mult) = helper_owned_selection(args.get(3).cloned(), multiple, field_str, &mut sel_setup)?;
            let (mut setup, expr) = collection_options(
                &args[0],
                &v,
                &t,
                sel,
                blank,
                mult,
                field_str,
                ctx,
            )?;
            if !sel_setup.is_empty() {
                sel_setup.extend(setup);
                setup = sel_setup;
            }
            return Some((setup, expr));
        }
        // Bare container straight from `f.select :field, <container>` —
        // Rails selects against the record's current value (or normalized explicit `selected:`).
        _ => {
            if explicit_selected {
                let (sel, mult) = normalize_explicit_selected(field_current, field_str, &mut sel_setup);
                (choices.clone(), sel, mult)
            } else {
                // Only the record's own value: a selection array given explicitly still selects by membership.
                // None for a form without a record: a nil is no list to look in.
                let read = !matches!(&*field_current.node, ExprNode::Lit { value: Literal::Nil });
                (choices.clone(), read.then_some(field_current), multiple && !scalar_current)
            }
        }
    };

    let blank = blank.to_vec();
    let (mut setup, expr) = match &*container.node {
        // A Hash written out: each pair an option, or a group of them where the value is a list (`grouped_choices?`).
        ExprNode::Hash { entries, .. } if !entries.is_empty() => {
            let grouped = matches!(&*entries[0].1.node, ExprNode::Array { .. });
            let mut parts = blank;
            let mut setup: Vec<Expr> = Vec::new();
            for (i, (label, held)) in entries.iter().enumerate() {
                let label = to_s(label.clone());
                if !grouped {
                    push_dynamic_option(&mut parts, label, to_s(held.clone()), &[], selected.as_ref(), multiple);
                    continue;
                }
                let current = selected.clone().unwrap_or_else(super::nil_lit);
                let (own, options) = emit_select_options(held, current, false, &[], multiple, false, &format!("{field_str}_{i}"), ctx)?;
                setup.extend(own);
                parts.push(InterpPart::Text { value: "<optgroup label=\"".to_string() });
                parts.push(InterpPart::Expr { expr: view_helpers_call("html_escape", vec![label]) });
                parts.push(InterpPart::Text { value: "\">".to_string() });
                parts.push(InterpPart::Expr { expr: options });
                parts.push(InterpPart::Text { value: "</optgroup>".to_string() });
            }
            (setup, string_interp(parts))
        }
        // `[["G", [1, 2]], …]`: the same groups as an Array of pairs.
        ExprNode::Array { elements, .. } if !elements.is_empty() && elements.iter().all(|e| option_group(e).is_some()) => {
            let entries = elements.iter().filter_map(option_group).collect();
            let hash = Expr::new(container.span, ExprNode::Hash { entries, kwargs: false });
            emit_select_options(&hash, selected.clone().unwrap_or_else(super::nil_lit), false, &blank, multiple, false, field_str, ctx)?
        }
        // Fully literal array — static options.
        ExprNode::Array { elements, .. }
            if elements.iter().all(|e| literal_choice(e).is_some()) =>
        {
            let mut parts: Vec<InterpPart> = blank;
            for e in elements {
                let (text, value) = literal_choice(e).expect("checked literal");
                push_static_option(&mut parts, &text, &value, selected.as_ref(), multiple);
            }
            (Vec::new(), string_interp(parts))
        }
        // A literal array of `[text, value]` / `[text, value, {attrs}]` elements written as expressions: one option per
        // element, as Rails' `option_text_and_value` takes first and last and `option_html_attributes` the Hash.
        ExprNode::Array { elements, .. } if !elements.is_empty() && elements.iter().all(|e| option_element(e).is_some()) => {
            let mut parts: Vec<InterpPart> = blank;
            let mut setup: Vec<Expr> = Vec::new();
            // Read once each, in the order written, as Rails builds the array before the options: the selection test and
            // `value=` otherwise each run the expression.
            let mut once = |e: Expr, what: String| -> Expr {
                if matches!(&*e.node, ExprNode::Lit { .. } | ExprNode::Var { .. }) {
                    return e;
                }
                let name = Symbol::from(format!("rh_option_{what}_{field_str}"));
                setup.push(Expr::new(Span::synthetic(), ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() },
                    value: e,
                }));
                Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name })
            };
            let mut read: Vec<(Expr, Expr, Vec<(String, Expr)>)> = Vec::new();
            for (i, e) in elements.iter().enumerate() {
                let (text, value, attrs) = option_element(e).expect("checked element");
                let text = once(text, format!("text{i}"));
                let value = once(value, format!("value{i}"));
                read.push((text, value, attrs));
            }
            drop(once);
            for (text, value, attrs) in read {
                push_dynamic_option(&mut parts, to_s(text), to_s(value), &attrs, selected.as_ref(), multiple);
            }
            (setup, string_interp(parts))
        }
        // `<literal array> + <coll>.map { |x| [...] }` — static prefix,
        // then a loop over the map source.
        ExprNode::Send { recv: Some(prefix), method, args, block: None, .. }
            if method.as_str() == "+" && args.len() == 1 =>
        {
            let ExprNode::Array { elements, .. } = &*prefix.node else { return None };
            if !elements.iter().all(|e| literal_choice(e).is_some()) {
                return None;
            }
            let mut parts = blank;
            for e in elements {
                let (text, value) = literal_choice(e).expect("checked literal");
                push_static_option(&mut parts, &text, &value, selected.as_ref(), multiple);
            }
            map_loop_options(&args[0], selected.as_ref(), multiple, field_str, parts, ctx)?
        }
        // Bare `<coll>.map { |x| [...] }`.
        ExprNode::Send { method, block: Some(_), .. } if method.as_str() == "map" => {
            map_loop_options(&container, selected.as_ref(), multiple, field_str, blank, ctx)?
        }
        // `collect`, its alias: the pairs as `map`'s. A block answering one
        // value per element runs as written under the scalar loop below,
        // whatever its parameters; pairs the map loop can't inline go to
        // the general fallback.
        ExprNode::Send { method, block: Some(block), .. } if method.as_str() == "collect" => {
            if let Some(found) = map_loop_options(&container, selected.as_ref(), multiple, field_str, blank.clone(), ctx) {
                found
            } else if block_answers_array(block) {
                return None;
            } else {
                scalar_select_loop(&container, selected.as_ref(), multiple, field_str, blank, ctx)
            }
        }
        // Any other container expr: flat scalar/pair loop when proven scalar or
        // 2-element tuple (e.g. `Hash#to_a` like `Article::SOURCES.to_a`, which
        // `scalar_select_loop` unpacks inline on every target including Spinel);
        // on Ruby-family, an untyped/non-tuple container (e.g. `form.memory_options`,
        // `Agent.kind_options`, `CONSTANT_PAIRS`) falls through to `select_options_for`
        // so `[label, value]` pairs unpack at runtime.
        _ => {
            let proven_inline_array = matches!(
                &container.ty,
                Some(crate::ty::Ty::Array { elem })
                    if matches!(
                        &**elem,
                        crate::ty::Ty::Str
                            | crate::ty::Ty::Int
                            | crate::ty::Ty::Float
                            | crate::ty::Ty::Sym
                            | crate::ty::Ty::Bool
                    ) || matches!(&**elem, crate::ty::Ty::Tuple { elems } if elems.len() == 2)
            );
            if ctx.form_with_entry && !proven_inline_array {
                return None;
            }
            scalar_select_loop(&container, selected.as_ref(), multiple, field_str, blank, ctx)
        }
    };
    if !sel_setup.is_empty() {
        sel_setup.extend(setup);
        setup = sel_setup;
    }
    Some((setup, expr))
}

/// An array literal `[label, [choice, …]]`.
fn option_group(e: &Expr) -> Option<(Expr, Expr)> {
    match &*e.node {
        ExprNode::Array { elements, .. } => match elements.as_slice() {
            [label, held] if matches!(&*held.node, ExprNode::Array { .. }) => Some((label.clone(), held.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// An array literal `[text, value]`, `[text, value, {attrs}]` or `[text, {attrs}, value]` with literal attribute names.
fn option_element(e: &Expr) -> Option<(Expr, Expr, Vec<(String, Expr)>)> {
    let ExprNode::Array { elements, .. } = &*e.node else { return None };
    let is_hash = |x: &Expr| matches!(&*x.node, ExprNode::Hash { .. });
    let (text, value, hash) = match elements.as_slice() {
        [t, v] if !is_hash(t) && !is_hash(v) => (t, v, None),
        [t, v, a] if is_hash(a) && !is_hash(t) && !is_hash(v) => (t, v, Some(a)),
        [t, a, v] if is_hash(a) && !is_hash(t) && !is_hash(v) => (t, v, Some(a)),
        _ => return None,
    };
    let mut attrs = Vec::new();
    if let Some(a) = hash {
        let ExprNode::Hash { entries, .. } = &*a.node else { return None };
        for (k, v) in entries {
            let name = match &*k.node {
                ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
                _ => return None,
            };
            attrs.push((name, v.clone()));
        }
    }
    Some((text.clone(), value.clone(), attrs))
}

/// `[text_lit, value_lit]` pair or bare scalar literal → compile-time
/// (text, value) strings. Triples and dynamic elements return None.
fn literal_choice(e: &Expr) -> Option<(String, String)> {
    fn scalar(e: &Expr) -> Option<String> {
        match &*e.node {
            ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
            ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
            _ => None,
        }
    }
    match &*e.node {
        ExprNode::Array { elements, .. } if elements.len() == 2 => {
            Some((scalar(&elements[0])?, scalar(&elements[1])?))
        }
        _ => {
            let s = scalar(e)?;
            Some((s.clone(), s))
        }
    }
}

fn blank_option_prefix(include_blank: bool) -> Vec<InterpPart> {
    if include_blank {
        vec![InterpPart::Text {
            value: "<option value=\"\" label=\" \"></option>".to_string(),
        }]
    } else {
        Vec::new()
    }
}

/// `<option[ selected] value="V">TEXT</option>` with compile-time text
/// and value; the selected ternary is the only dynamic piece.
fn push_static_option(
    parts: &mut Vec<InterpPart>,
    text: &str,
    value: &str,
    selected: Option<&Expr>,
    multiple: bool,
) {
    parts.push(InterpPart::Text { value: "<option".to_string() });
    if let Some(sel) = selected {
        push_marks(parts, sel, lit_str(value.to_string()), multiple);
    }
    parts.push(InterpPart::Text {
        value: format!(
            " value=\"{}\">{}</option>",
            html_escape_static(value),
            html_escape_static(text)
        ),
    });
}

/// `<option[ selected] value="#{he(v)}"[ attrs]>#{he(t)}</option>` with
/// runtime text/value/attr exprs (loop bodies).
fn push_dynamic_option(
    parts: &mut Vec<InterpPart>,
    text: Expr,
    value: Expr,
    attrs: &[(String, Expr)],
    selected: Option<&Expr>,
    multiple: bool,
) {
    parts.push(InterpPart::Text { value: "<option".to_string() });
    if let Some(sel) = selected {
        push_marks(parts, sel, value.clone(), multiple);
    }
    parts.push(InterpPart::Text { value: " value=\"".to_string() });
    parts.push(InterpPart::Expr { expr: view_helpers_call("html_escape", vec![value]) });
    parts.push(InterpPart::Text { value: "\"".to_string() });
    for (name, v) in attrs {
        parts.push(InterpPart::Text { value: format!(" {name}=\"") });
        // `raw(...)` attr values are html_safe by contract (lobsters'
        // `"data-title" => raw(html)`) — splice unescaped.
        if let Some(inner) = raw_call_arg(v) {
            parts.push(InterpPart::Expr { expr: quoted(to_s(inner.clone())) });
        } else if is_truncate_safe(v) {
            parts.push(InterpPart::Expr { expr: quoted(v.clone()) });
        } else if is_escape_call(v) {
            // `ERB::Util.html_escape(html)` / `h(html)` answers a safe buffer, which Rails' `tag_option` writes as is.
            parts.push(InterpPart::Expr { expr: to_s(v.clone()) });
        } else {
            parts.push(InterpPart::Expr {
                expr: view_helpers_call("html_escape", vec![lit_str_coerce(v.clone())]),
            });
        }
        parts.push(InterpPart::Text { value: "\"".to_string() });
    }
    parts.push(InterpPart::Text { value: ">".to_string() });
    parts.push(InterpPart::Expr { expr: view_helpers_call("html_escape", vec![text]) });
    parts.push(InterpPart::Text { value: "</option>".to_string() });
}

/// Not left as it is: Rails' `tag_option` encodes a `"` in an html-safe value too, or it would close the attribute.
fn quoted(value: Expr) -> Expr {
    send(Some(value), "gsub", vec![lit_str("\"".to_string()), lit_str("&quot;".to_string())], None, true)
}

fn is_truncate_safe(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(r), method, .. } if method.as_str() == "truncate_safe"
        && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "ViewHelpers")))
}

fn is_escape_call(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            matches!(method.as_str(), "h" | "html_escape") && args.len() == 1
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } => {
            matches!(method.as_str(), "h" | "html_escape")
                && args.len() == 1
                && matches!(&*r.node, ExprNode::Const { path }
                    if matches!(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(), ["ERB", "Util"] | ["ActionView", "ViewHelpers"]))
        }
        _ => false,
    }
}

fn push_marks(parts: &mut Vec<InterpPart>, selected: &Expr, value: Expr, multiple: bool) {
    let ExprNode::Send { recv: None, method, args, .. } = &*selected.node else {
        return parts.push(option_mark("selected", selected.clone(), value, multiple));
    };
    let (MARKED_OPTIONS, [selected, disabled, off]) = (method.as_str(), args.as_slice()) else {
        return parts.push(option_mark("selected", selected.clone(), value, multiple));
    };
    if !matches!(&*selected.node, ExprNode::Lit { value: Literal::Nil }) {
        parts.push(option_mark("selected", selected.clone(), value.clone(), multiple));
    }
    let listed = matches!(&*off.node, ExprNode::Lit { value: Literal::Bool { value: true } });
    parts.push(option_mark("disabled", disabled.clone(), value, listed));
}

/// ` selected="selected"` when `sel.to_s == value.to_s` — or, for a
/// `multiple: true` select, when the selected ARRAY includes the value
/// (Rails marks every member; lobsters' tags picker selects against
/// `story.tags_a`).
fn option_mark(name: &str, sel: Expr, value: Expr, multiple: bool) -> InterpPart {
    let cond = if multiple {
        send(Some(sel), "include?", vec![to_s(value)], None, false)
    } else {
        send(Some(to_s(sel)), "==", vec![to_s(value)], None, false)
    };
    InterpPart::Expr {
        expr: Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond,
                then_branch: lit_str(format!(" {name}=\"{name}\"")),
                else_branch: lit_str(String::new()),
            },
        ),
    }
}

/// `options_from_collection_for_select(coll, "v", "t"[, sel])` — loop
/// with STATIC reader calls (`r.v` / `r.t`; the method names are
/// literals at every corpus site, so no runtime-name dispatch
/// survives).
fn collection_options(
    coll: &Expr,
    value_method: &str,
    text_method: &str,
    selected: Option<Expr>,
    blank: &[InterpPart],
    multiple: bool,
    field_str: &str,
    ctx: &ViewCtx,
) -> Option<(Vec<Expr>, Expr)> {
    let el = Symbol::from("_choice");
    let el_ref =
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: el.clone() });
    let value = send(Some(el_ref.clone()), value_method, Vec::new(), None, false);
    let text = send(Some(el_ref), text_method, Vec::new(), None, false);
    let mut option = Vec::new();
    push_dynamic_option(&mut option, to_s(text), to_s(value), &[], selected.as_ref(), multiple);
    let (setup, var) = each_loop(
        coll,
        el,
        string_interp(option),
        field_str,
        blank.to_vec(),
        ctx,
    );
    Some((setup, var))
}

/// `option_groups_from_collection_for_select(coll, "group", "label", "v", "t"[, sel])`: each element an `<optgroup>`
/// of the options its group method answers.
fn grouped_collection_options(
    coll: &Expr,
    [group_method, label_method, value_method, text_method]: [&str; 4],
    selected: Option<Expr>,
    blank: &[InterpPart],
    multiple: bool,
    field_str: &str,
    ctx: &ViewCtx,
) -> (Vec<Expr>, Expr) {
    let read = |of: &str, method: &str| {
        send(Some(Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(of) })), method, Vec::new(), None, false)
    };
    let var = Symbol::from(format!("_options_{field_str}"));
    // Read once, as Rails does: it is compared with the selection and written.
    let value = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from("_value") });
    let bind = Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: Symbol::from("_value") }, value: to_s(read("_choice", value_method)) },
    );
    let mut option = Vec::new();
    push_dynamic_option(&mut option, to_s(read("_choice", text_method)), value, &[], selected.as_ref(), multiple);
    let options = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: vec![Symbol::from("_choice")],
            block_param: None,
            block_locals: Vec::new(),
            body: super::seq(vec![bind, options_append(&var, string_interp(option))]),
            block_style: crate::expr::BlockStyle::Do,
        },
    );
    // Not written into the text: Rails leaves `label` out where the method answers nil.
    let mut open = vec![InterpPart::Text { value: "<optgroup".to_string() }];
    append_attr_parts(&mut open, &[(lit_sym(Symbol::from("label")), read("_group", label_method))]);
    open.push(InterpPart::Text { value: ">".to_string() });
    let open = string_interp(open);
    let body = super::seq(vec![
        options_append(&var, open),
        send(Some(read("_group", group_method)), "each", Vec::new(), Some(options), false),
        options_append(&var, lit_str("</optgroup>".to_string())),
    ]);
    each_loop_with_body(coll, Symbol::from("_group"), body, field_str, blank.to_vec(), ctx)
}

/// Whether a block's last expression is an array literal (`[text, value]`).
fn block_answers_array(block: &Expr) -> bool {
    let ExprNode::Lambda { body, .. } = &*block.node else { return false };
    let last = match &*body.node {
        ExprNode::Seq { exprs } => exprs.last(),
        _ => Some(body),
    };
    last.is_some_and(|e| matches!(&*e.node, ExprNode::Array { .. }))
}

/// Whether `e` holds a `next` or `break` for the block it sits in (nested
/// blocks keep their own).
fn exits_block(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Next { .. } | ExprNode::Break { .. } => true,
        ExprNode::Lambda { .. } => false,
        node => {
            let mut found = false;
            node.for_each_child(&mut |child| found |= exits_block(child));
            found
        }
    }
}

/// One `<option>` per element of `container`, its `to_s` as text and value.
fn scalar_select_loop(
    container: &Expr,
    selected: Option<&Expr>,
    multiple: bool,
    field_str: &str,
    blank: Vec<InterpPart>,
    ctx: &ViewCtx,
) -> (Vec<Expr>, Expr) {
    let el = Symbol::from("_choice");
    let el_ref = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: el.clone() });
    let mut option = Vec::new();
    // Rails' `option_text_and_value` takes an element's first and last as text and value; a pair typed as such (a
    // Hash's `to_a`, lobsters' `User::AVATAR_SOURCES.to_a`) is split here, as the runtime can't ask it `first`.
    let pairs = matches!(container.ty.as_ref(), Some(crate::ty::Ty::Array { elem })
        if matches!(&**elem, crate::ty::Ty::Tuple { elems } if elems.len() == 2));
    let (text, value) = if pairs {
        let at = |i: i64| Expr::new(Span::synthetic(), ExprNode::Send {
            recv: Some(el_ref.clone()),
            method: Symbol::from("[]"),
            args: vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: i } })],
            block: None,
            parenthesized: false,
        });
        (to_s(at(0)), to_s(at(1)))
    } else {
        (to_s(el_ref.clone()), to_s(el_ref))
    };
    push_dynamic_option(&mut option, text, value, &[], selected, multiple);
    each_loop(container, el, string_interp(option), field_str, blank, ctx)
}

/// `<coll>.map { |x| [text, value] / [text, {attrs}, value] }` (or
/// `collect`) — loop
/// over the map SOURCE with the lambda's element exprs inlined (the
/// loop rebinds the lambda's own param name, so the exprs read it
/// directly).
fn map_loop_options(
    map_call: &Expr,
    selected: Option<&Expr>,
    multiple: bool,
    field_str: &str,
    prefix: Vec<InterpPart>,
    ctx: &ViewCtx,
) -> Option<(Vec<Expr>, Expr)> {
    let ExprNode::Send { recv: Some(coll), method, block: Some(block), .. } = &*map_call.node
    else {
        return None;
    };
    if !matches!(method.as_str(), "map" | "collect") {
        return None;
    }
    let ExprNode::Lambda { extra_params, params, rest_param, body, .. } = &*block.node else { return None };
    // One element parameter: the loop binds only that one.
    if !extra_params.is_empty() || rest_param.is_some() || params.len() != 1 {
        return None;
    }
    // The loop appends one option per element, so a `next` or `break`
    // answering the block's value would skip it instead.
    if exits_block(body) {
        return None;
    }
    let el = params.first().cloned()?;
    // The lambda pieces were argument-position code the template walk
    // never touched — run the helper rewrite over them so `h(x)` (the
    // ERB escape alias in lobsters' tags picker) and friends ground to
    // ViewHelpers before hoisting.
    let body = super::walker::rewrite_helpers_in_expr(body, ctx);
    // The lambda body: a bare `[text, …]` literal, or a Seq of
    // per-element statements ENDING in one (lobsters' tags picker
    // builds an `html` local across conditionals before the triple) —
    // the leading statements hoist into the loop body ahead of the
    // option append, where the element param is still in scope.
    let (leading, array_elements): (Vec<Expr>, _) = match &*body.node {
        ExprNode::Array { elements, .. } => (Vec::new(), elements.clone()),
        ExprNode::Seq { exprs } => match exprs.split_last() {
            Some((last, init)) => match &*last.node {
                ExprNode::Array { elements, .. } => (init.to_vec(), elements.clone()),
                _ => return None,
            },
            None => return None,
        },
        _ => return None,
    };
    // Pair `[text, value]`, or triple with the attrs hash in EITHER
    // position Rails accepts: `[text, {attrs}, value]` (messages) and
    // `[text, value, {attrs}]` (the documented form; lobsters' tags).
    let (text, attrs_hash, value) = match array_elements.as_slice() {
        [t, v] if !matches!(&*v.node, ExprNode::Hash { .. }) => (t.clone(), None, v.clone()),
        [t, a, v] if matches!(&*a.node, ExprNode::Hash { .. }) => {
            (t.clone(), Some(a.clone()), v.clone())
        }
        [t, v, a] if matches!(&*a.node, ExprNode::Hash { .. }) => {
            (t.clone(), Some(a.clone()), v.clone())
        }
        _ => return None,
    };
    let mut attrs: Vec<(String, Expr)> = Vec::new();
    if let Some(a) = attrs_hash {
        let ExprNode::Hash { entries, .. } = &*a.node else { return None };
        for (k, v) in entries {
            let name = match &*k.node {
                ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
                _ => return None,
            };
            attrs.push((name, v.clone()));
        }
    }
    let mut option = Vec::new();
    push_dynamic_option(&mut option, to_s(text), to_s(value), &attrs, selected, multiple);
    let mut loop_body = leading;
    loop_body.push(options_append(
        &Symbol::from(format!("_options_{field_str}")),
        string_interp(option),
    ));
    Some(each_loop_with_body(
        coll,
        el,
        seq_of(loop_body),
        field_str,
        prefix,
        ctx,
    ))
}

fn seq_of(mut exprs: Vec<Expr>) -> Expr {
    if exprs.len() == 1 {
        exprs.remove(0)
    } else {
        Expr::new(Span::synthetic(), ExprNode::Seq { exprs })
    }
}

/// Build `(setup, options_var_ref)`: a `_options_<field>` accumulator
/// seeded with any static prefix, an `each` loop appending one option
/// per element, and the Var read that splices into the `<select>`.
fn each_loop(
    coll: &Expr,
    el: Symbol,
    option_interp: Expr,
    field_str: &str,
    prefix: Vec<InterpPart>,
    ctx: &ViewCtx,
) -> (Vec<Expr>, Expr) {
    let body = options_append(
        &Symbol::from(format!("_options_{field_str}")),
        option_interp,
    );
    each_loop_with_body(coll, el, body, field_str, prefix, ctx)
}

/// Like `each_loop`, but the caller supplies the FULL loop body (the
/// Seq-bodied map arm hoists per-element statements ahead of its
/// option append).
fn each_loop_with_body(
    coll: &Expr,
    el: Symbol,
    loop_body: Expr,
    field_str: &str,
    prefix: Vec<InterpPart>,
    _ctx: &ViewCtx,
) -> (Vec<Expr>, Expr) {
    let var_name = Symbol::from(format!("_options_{field_str}"));
    let mut setup: Vec<Expr> = Vec::new();
    setup.push(super::assign_accumulator_string_new(var_name.as_str()));
    if !prefix.is_empty() {
        setup.push(options_append(&var_name, string_interp(prefix)));
    }
    let lambda = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
            params: vec![el],
            block_param: None,
            block_locals: Vec::new(),
            body: loop_body,
            block_style: crate::expr::BlockStyle::Do,
        },
    );
    setup.push(send(Some(coll.clone()), "each", Vec::new(), Some(lambda), false));
    let var_ref =
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: var_name });
    (setup, var_ref)
}

fn options_append(var: &Symbol, value: Expr) -> Expr {
    let var_ref =
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: var.clone() });
    send(Some(var_ref), "<<", vec![value], None, false)
}

/// Compile-time HTML escape for static option text/values (same 5-char
/// set as `ViewHelpers::HTML_ESCAPES`).
fn html_escape_static(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// A `"literal"` / `:symbol` literal's string value.
fn literal_text(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
        _ => str_or_sym_lit(e),
    }
}

fn str_or_sym_lit(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    }
}

/// `<button name="button" type="submit"<opts>>TEXT</button>` — the
/// default type yields to a caller-supplied `type:` opt.
/// Bare `<%= button_tag content, opts %>` — the builder-less sibling
/// of `form.button`, riding the same `<button>` emission (lobsters'
/// story-form "Fetch Title" button). Blockless form only; no corpus
/// site passes a block.
pub(super) fn emit_button_tag(args: &[Expr], ctx: &ViewCtx) -> Vec<Expr> {
    let (positional, opts) = split_args(args, false);
    // Rails' `content_tag :button, content || "Button"`.
    let text = lit_str("Button".to_string());
    emit_button(Some(button_text(&positional).unwrap_or(&text)), opts.as_slice(), ctx)
}

/// `<%= button_tag(opts) do %> … <% end %>` — the BLOCK spelling of the
/// builder-less button, where the label is template markup rather than a
/// string argument.
///
/// The blockless sibling above rides the dispatch that matches
/// `block: None`; the block form fell past it, and past the generic
/// block-helper arm too, surviving into the emit as a literal
/// `button_tag(…) do _cap = … end` — a call no target defines. campfire
/// writes it at four sites (the message editor's save and delete
/// buttons, the direct-room composer), and it is where the spinel build
/// stopped.
///
/// Open tag from [`button_open_parts`], the same owner the blockless
/// spelling and the tag builder's helper-body form both call, so the
/// three cannot disagree about Rails' `name`/`type` defaults. The body
/// is template buffer ops, so it is WALKED against the outer accumulator
/// rather than captured — the same open/walk/close splice
/// `emit_form_builder_block_inline`'s Button arm uses.
///
/// Rails reads a Hash first argument as the OPTIONS when a block is
/// given, which is what `split_args` already does with every Hash it
/// sees; no corpus site passes button content BOTH ways.
pub(super) fn emit_button_tag_block(
    args: &[Expr],
    block: &Expr,
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    let ExprNode::Lambda { extra_params, params, body, .. } = &*block.node else {
        return None;
    };
    if !extra_params.is_empty() {
        return None;
    }
    let (_positional, opts) = split_args(args, false);
    let mut out =
        vec![accumulator_append_call(string_interp(button_open_parts(opts.as_slice())), ctx)];
    let inner = ctx.with_locals(params.iter().map(|p| p.as_str().to_string()));
    out.extend(walk_body(body, &inner));
    out.push(accumulator_append_call(lit_str("</button>".to_string()), ctx));
    Some(out)
}

/// Bare `<%= check_box_tag name[, value[, checked]][, opts] %>` — the
/// model-less checkbox: `<input type="checkbox" name="N" id="I"
/// value="V"[ checked="checked"][opts]>` in Rails' attr order. The
/// default id is Rails' sanitize_to_id of the name — compile-time for
/// a literal name, the typed runtime helper for an interp (`"tags[
/// #{tag.tag}]"` on the filters page); an explicit `id:` opt wins
/// (messages' delete_all). The third positional is the checked
/// EXPRESSION (`@filtered_tags.include?(tag.id)`) — a plain ternary.
pub(super) fn emit_check_box_tag(args: &[Expr], ctx: &ViewCtx) -> Vec<Expr> {
    let (positional, opts) = split_args(args, false);
    let Some(name) = positional.first() else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let is_id_key = |k: &Expr| {
        matches!(
            &*k.node,
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "id"
        ) || matches!(
            &*k.node,
            ExprNode::Lit { value: Literal::Str { value } } if value == "id"
        )
    };
    let explicit_id = opts.iter().rev().find_map(|(k, v)| is_id_key(k).then(|| (*v).clone()));
    let attr_opts: Vec<(Expr, Expr)> = opts
        .iter()
        .filter(|(k, _)| !is_id_key(k))
        .cloned()
        .collect();

    let mut parts: Vec<InterpPart> = Vec::new();
    parts.push(InterpPart::Text { value: "<input type=\"checkbox\" name=\"".to_string() });
    let name_lit = match &*name.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    };
    match &name_lit {
        Some(lit) => parts.push(InterpPart::Text { value: html_escape_static(lit) }),
        None => parts.push(InterpPart::Expr {
            expr: view_helpers_call("html_escape", vec![to_s((*name).clone())]),
        }),
    }
    parts.push(InterpPart::Text { value: "\"".to_string() });
    match explicit_id {
        Some(id) => match &*id.node {
            ExprNode::Lit { value: Literal::Nil } => {}
            ExprNode::Lit { value: Literal::Str { value } } => {
                parts.push(InterpPart::Text {
                    value: format!(" id=\"{}\"", html_escape_static(value)),
                });
            }
            _ => super::attr_parts::push_escaped_attr(&mut parts, "id", &id),
        },
        None => {
            parts.push(InterpPart::Text { value: " id=\"".to_string() });
            match &name_lit {
                Some(lit) => {
                    parts.push(InterpPart::Text { value: sanitize_to_id_static(lit) })
                }
                // sanitize_to_id's output alphabet is attr-safe by
                // construction — no escape wrapper needed.
                None => parts.push(InterpPart::Expr {
                    expr: view_helpers_call("sanitize_to_id", vec![to_s((*name).clone())]),
                }),
            }
            parts.push(InterpPart::Text { value: "\"".to_string() });
        }
    }
    parts.push(InterpPart::Text { value: " value=\"".to_string() });
    match positional.get(1) {
        None => parts.push(InterpPart::Text { value: "1".to_string() }),
        Some(v) => match &*v.node {
            ExprNode::Lit { value: Literal::Str { value } } => {
                parts.push(InterpPart::Text { value: html_escape_static(value) })
            }
            _ => parts.push(InterpPart::Expr {
                expr: view_helpers_call("html_escape", vec![to_s((*v).clone())]),
            }),
        },
    }
    parts.push(InterpPart::Text { value: "\"".to_string() });
    if let Some(checked) = positional.get(2) {
        parts.push(InterpPart::Expr {
            expr: Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: (*checked).clone(),
                    then_branch: lit_str(" checked=\"checked\"".to_string()),
                    else_branch: lit_str(String::new()),
                },
            ),
        });
    }
    append_attr_parts(&mut parts, &attr_opts);
    parts.push(InterpPart::Text { value: ">".to_string() });
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// Bare `<%= radio_button_tag name, value[, checked][, opts] %>` —
/// `<input type="radio" name="…" id="…" value="…"[ checked="checked"][opts]>`.
/// Default `id` is `#{sanitize_to_id(name)}_#{sanitize_to_id(value)}`
/// (Rails' `FormTagHelper#radio_button_tag`); `type:`, `name:`, `id:`, and
/// `value:` options override the defaults in place. All dynamic arguments and
/// option expressions are evaluated once in source order into non-colliding
/// temporaries before rendering attributes. When the argument shape is not
/// statically known (e.g. a local Hash variable passed in the 3rd or 4th slot,
/// splats, or dynamic option keys), falls back to `ViewHelpers.radio_button_tag`.
pub(super) fn emit_radio_button_tag(args: &[Expr], ctx: &ViewCtx) -> Vec<Expr> {
    fn fallback_runtime(args: &[Expr], ctx: &ViewCtx) -> Vec<Expr> {
        let rewritten: Vec<Expr> = args
            .iter()
            .map(|a| super::walker::rewrite_helpers_in_expr(a, ctx))
            .collect();
        let has_dynamic = args.iter().any(is_dynamic_arg);
        let helper = if !has_dynamic && rewritten.len() == 3 {
            "radio_button_tag_3"
        } else if !has_dynamic && rewritten.len() == 4 {
            "radio_button_tag_4"
        } else {
            "radio_button_tag"
        };
        vec![accumulator_append_call(
            view_helpers_call(helper, rewritten),
            ctx,
        )]
    }

    fn is_statically_non_hash(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Lit {
                value: Literal::Bool { .. }
                    | Literal::Nil
                    | Literal::Int { .. }
                    | Literal::Float { .. }
                    | Literal::Str { .. }
                    | Literal::Sym { .. },
            } => true,
            ExprNode::BoolOp { left, right, .. } => {
                is_statically_non_hash(left) && is_statically_non_hash(right)
            }
            ExprNode::Send { method, .. } => matches!(
                method.as_str(),
                "==" | "!=" | "<" | "<=" | ">" | ">=" | "!" | "=~" | "!~"
            ),
            _ => false,
        }
    }

    fn is_dynamic_arg(e: &Expr) -> bool {
        matches!(
            &*e.node,
            ExprNode::Splat { .. }
                | ExprNode::KeywordSplat { .. }
                | ExprNode::ForwardArgs
                | ExprNode::ForwardKeywords
                | ExprNode::ForwardKeywordsWithPairs { .. }
        )
    }

    fn key_of(k: &Expr) -> Option<&str> {
        match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
            ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
            _ => None,
        }
    }

    fn normalize_key(k: &Expr) -> Option<Expr> {
        match &*k.node {
            ExprNode::Lit { value: Literal::Sym { .. } } => Some(k.clone()),
            ExprNode::Lit { value: Literal::Str { value } } => Some(Expr::new(
                k.span,
                ExprNode::Lit { value: Literal::Sym { value: Symbol::from(value.as_str()) } },
            )),
            _ => None,
        }
    }

    fn is_pure_literal(e: &Expr) -> bool {
        matches!(
            &*e.node,
            ExprNode::Lit {
                value: Literal::Str { .. }
                    | Literal::Sym { .. }
                    | Literal::Int { .. }
                    | Literal::Float { .. }
                    | Literal::Bool { .. }
                    | Literal::Nil
            }
        )
    }

    if args.len() < 2 || args.len() > 4 || args.iter().any(is_dynamic_arg) {
        return fallback_runtime(args, ctx);
    }
    if matches!(&*args[0].node, ExprNode::Hash { .. })
        || matches!(&*args[1].node, ExprNode::Hash { .. })
    {
        return fallback_runtime(args, ctx);
    }

    let name = &args[0];
    let value_expr = &args[1];
    let (checked_expr, raw_opts): (Option<&Expr>, &[(Expr, Expr)]) = match args.len() {
        2 => (None, &[]),
        3 => match &*args[2].node {
            ExprNode::Hash { entries, .. } => (None, entries.as_slice()),
            _ if is_statically_non_hash(&args[2]) => (Some(&args[2]), &[]),
            _ => return fallback_runtime(args, ctx),
        },
        4 => match &*args[3].node {
            ExprNode::Hash { entries, .. } => (Some(&args[2]), entries.as_slice()),
            _ => return fallback_runtime(args, ctx),
        },
        _ => unreachable!(),
    };

    // Mirror `ActionView::ViewHelpers.xml_name_escape` so literal option keys
    // omit blank names and escape unsafe characters while staying on the inline
    // attribute path (preserving `class:` array normalization on strict targets).
    fn xml_name_escape_static(name: &str) -> String {
        if name.is_empty()
            || name
                .bytes()
                .all(|b| matches!(b, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' '))
        {
            return String::new();
        }
        let mut out = String::with_capacity(name.len());
        for (i, ch) in name.chars().enumerate() {
            let valid = if i == 0 {
                matches!(ch, '@' | ':' | 'A'..='Z' | '_' | 'a'..='z')
            } else {
                matches!(
                    ch,
                    '@' | ':' | 'A'..='Z' | '_' | 'a'..='z' | '.' | '0'..='9' | '-'
                )
            };
            out.push(if valid { ch } else { '_' });
        }
        out
    }

    // Every option key (and nested data:/aria: key) must be a literal Symbol or
    // String for compile-time lowering; dynamic keys fall back to the runtime helper.
    for (k, v) in raw_opts {
        let Some(k_str) = key_of(k) else {
            return fallback_runtime(args, ctx);
        };
        if matches!(k_str, "data" | "aria") {
            match &*v.node {
                ExprNode::Hash { entries, .. } => {
                    if entries.iter().any(|(dk, _)| key_of(dk).is_none()) {
                        return fallback_runtime(args, ctx);
                    }
                }
                ExprNode::Lit { value: Literal::Nil } => {}
                _ => return fallback_runtime(args, ctx),
            }
        }
    }

    // Float literals stay on the dynamic path so Ruby/target `Float#to_s`
    // formats `1.0` as `"1.0"` rather than Rust's `"1"`.
    let lit_text = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
        ExprNode::Lit { value: Literal::Bool { value } } => Some(value.to_string()),
        _ => None,
    };

    let mut fresh = |base: &str| loop {
        let n = ctx.temp_seq.get() + 1;
        ctx.temp_seq.set(n);
        let temp = format!("{base}_{n}");
        if !ctx.is_local(&temp)
            && !ctx.assigned_locals.contains(&temp)
            && !ctx.nested_assigned_locals.contains(&temp)
            && !args.iter().any(|e| super::walker::reads_name(e, &temp))
        {
            return Symbol::from(temp.as_str());
        }
    };

    let mut out: Vec<Expr> = Vec::new();
    let bind_temp = |base: &str,
                     val: Expr,
                     fresh: &mut dyn FnMut(&str) -> Symbol,
                     out: &mut Vec<Expr>|
     -> Expr {
        let var_name = fresh(base);
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: crate::expr::LValue::Var { id: VarId(0), name: var_name.clone() },
                value: val,
            },
        ));
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: var_name })
    };

    // 1. Positional `name` (keep raw value so nil omits `name=` while `""` keeps it).
    let name_lit = lit_text(name);
    let name_is_nil = matches!(&*name.node, ExprNode::Lit { value: Literal::Nil });
    let name_ref: Option<Expr> = if name_lit.is_some() || name_is_nil {
        None
    } else {
        let rewritten = super::walker::rewrite_helpers_in_expr(name, ctx);
        Some(bind_temp("rh_radio_name", rewritten, &mut fresh, &mut out))
    };

    // 2. Positional `value` (keep raw value so nil omits `value=` while `""` keeps it).
    let value_lit = lit_text(value_expr);
    let value_is_nil = matches!(&*value_expr.node, ExprNode::Lit { value: Literal::Nil });
    let value_ref: Option<Expr> = if value_lit.is_some() || value_is_nil {
        None
    } else {
        let rewritten = super::walker::rewrite_helpers_in_expr(value_expr, ctx);
        Some(bind_temp("rh_radio_value", rewritten, &mut fresh, &mut out))
    };

    // 3. Positional `checked` (evaluated before any options hash values).
    let checked_bound: Option<Expr> = checked_expr.map(|chk| {
        if is_pure_literal(chk) {
            chk.clone()
        } else {
            let rewritten = super::walker::rewrite_helpers_in_expr(chk, ctx);
            bind_temp("rh_radio_checked", rewritten, &mut fresh, &mut out)
        }
    });

    // 4. Options hash entries in source order (normalizing string keys to symbols
    //    and binding every dynamic option value once before rendering attributes).
    let mut explicit_type: Option<Expr> = None;
    let mut explicit_name: Option<Expr> = None;
    let mut explicit_id: Option<Expr> = None;
    let mut explicit_value: Option<Expr> = None;
    let mut explicit_checked: Option<Expr> = None;
    let mut raw_attr_opts: Vec<(Expr, Expr)> = Vec::new();
    for (k, v) in raw_opts {
        let norm_k = normalize_key(k).expect("validated literal key");
        let k_str = key_of(&norm_k).expect("normalized symbol key");
        let bound_v = if matches!(k_str, "data" | "aria") {
            if let ExprNode::Hash { entries, kwargs } = &*v.node {
                let mut bound_entries: Vec<(Expr, Expr)> = Vec::new();
                for (dk, dv) in entries {
                    let norm_dk = normalize_key(dk).expect("validated inner literal key");
                    let dk_str = key_of(&norm_dk).expect("normalized inner key");
                    let bv = if is_pure_literal(dv) {
                        dv.clone()
                    } else {
                        let rw = super::walker::rewrite_helpers_in_expr(dv, ctx);
                        bind_temp("rh_radio_opt", rw, &mut fresh, &mut out)
                    };
                    if let Some((_, slot)) =
                        bound_entries.iter_mut().find(|(ek, _)| key_of(ek) == Some(dk_str))
                    {
                        *slot = bv;
                    } else {
                        bound_entries.push((norm_dk, bv));
                    }
                }
                Expr::new(
                    v.span,
                    ExprNode::Hash { entries: bound_entries, kwargs: *kwargs },
                )
            } else {
                v.clone()
            }
        } else if k_str == "class" {
            if let ExprNode::Array { elements, style } = &*v.node {
                let bound_elems: Vec<Expr> = elements
                    .iter()
                    .map(|el| {
                        if is_pure_literal(el) {
                            el.clone()
                        } else {
                            let rw = super::walker::rewrite_helpers_in_expr(el, ctx);
                            bind_temp("rh_radio_opt", rw, &mut fresh, &mut out)
                        }
                    })
                    .collect();
                Expr::new(
                    v.span,
                    ExprNode::Array { elements: bound_elems, style: *style },
                )
            } else if is_pure_literal(v) {
                v.clone()
            } else {
                let rw = super::walker::rewrite_helpers_in_expr(v, ctx);
                bind_temp("rh_radio_opt", rw, &mut fresh, &mut out)
            }
        } else if is_pure_literal(v) {
            v.clone()
        } else {
            let rw = super::walker::rewrite_helpers_in_expr(v, ctx);
            bind_temp("rh_radio_opt", rw, &mut fresh, &mut out)
        };

        match k_str {
            "type" => explicit_type = Some(bound_v),
            "name" => explicit_name = Some(bound_v),
            "id" => explicit_id = Some(bound_v),
            "value" => explicit_value = Some(bound_v),
            "checked" if checked_bound.is_some() => explicit_checked = Some(bound_v),
            _ => {
                if let Some((_, slot)) =
                    raw_attr_opts.iter_mut().find(|(ek, _)| key_of(ek) == Some(k_str))
                {
                    *slot = bound_v;
                } else {
                    raw_attr_opts.push((norm_k, bound_v));
                }
            }
        }
    }

    // Apply `xml_name_escape` to every remaining option key (and flatten
    // nested `data:`/`aria:` entries with escaped `prefix-subkey` names) so
    // blank keys vanish and unsafe names escape without leaving the inline path.
    let mut attr_opts: Vec<(Expr, Expr)> = Vec::new();
    for (norm_k, bound_v) in raw_attr_opts {
        let k_str = key_of(&norm_k).expect("normalized symbol key");
        if matches!(k_str, "data" | "aria") {
            if let ExprNode::Hash { entries, .. } = &*bound_v.node {
                for (dk, dv) in entries {
                    let dk_str = key_of(dk).expect("normalized inner key");
                    let escaped =
                        xml_name_escape_static(&format!("{k_str}-{}", dk_str.replace('_', "-")));
                    if !escaped.is_empty() {
                        attr_opts.push((
                            Expr::new(
                                dk.span,
                                ExprNode::Lit {
                                    value: Literal::Sym { value: Symbol::from(escaped.as_str()) },
                                },
                            ),
                            dv.clone(),
                        ));
                    }
                }
            }
            continue;
        }
        let escaped = xml_name_escape_static(k_str);
        if escaped.is_empty() {
            continue;
        }
        let key_expr = if escaped == k_str {
            norm_k
        } else {
            Expr::new(
                norm_k.span,
                ExprNode::Lit {
                    value: Literal::Sym { value: Symbol::from(escaped.as_str()) },
                },
            )
        };
        attr_opts.push((key_expr, bound_v));
    }

    let push_explicit_attr = |parts: &mut Vec<InterpPart>, attr: &str, v: Expr| {
        if matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }) {
            return;
        }
        if let Some(lit) = lit_text(&v) {
            parts.push(InterpPart::Text {
                value: format!(" {attr}=\"{}\"", html_escape_static(&lit)),
            });
        } else {
            super::attr_parts::push_escaped_attr(parts, attr, &v);
        }
    };

    let mut parts: Vec<InterpPart> = Vec::new();
    parts.push(InterpPart::Text { value: "<input".to_string() });

    match explicit_type {
        Some(ty) => push_explicit_attr(&mut parts, "type", ty),
        None => parts.push(InterpPart::Text { value: " type=\"radio\"".to_string() }),
    }

    match explicit_name {
        Some(n) => push_explicit_attr(&mut parts, "name", n),
        None => {
            if !name_is_nil {
                match (&name_lit, &name_ref) {
                    (Some(lit), _) => {
                        parts.push(InterpPart::Text {
                            value: format!(" name=\"{}\"", html_escape_static(lit)),
                        });
                    }
                    (None, Some(vref)) => parts.push(InterpPart::Expr {
                        expr: view_helpers_call("name_attr", vec![vref.clone()]),
                    }),
                    (None, None) => {}
                }
            }
        }
    }

    match explicit_id {
        Some(id) => push_explicit_attr(&mut parts, "id", id),
        None => {
            parts.push(InterpPart::Text { value: " id=\"".to_string() });
            match (&name_lit, &name_ref) {
                (Some(lit), _) => {
                    parts.push(InterpPart::Text { value: sanitize_to_id_static(lit) })
                }
                (None, Some(vref)) => parts.push(InterpPart::Expr {
                    expr: view_helpers_call("sanitize_to_id", vec![to_s(vref.clone())]),
                }),
                (None, None) => {}
            }
            parts.push(InterpPart::Text { value: "_".to_string() });
            match (&value_lit, &value_ref) {
                (Some(lit), _) => {
                    parts.push(InterpPart::Text { value: sanitize_to_id_static(lit) })
                }
                (None, Some(vref)) => parts.push(InterpPart::Expr {
                    expr: view_helpers_call("sanitize_to_id", vec![to_s(vref.clone())]),
                }),
                (None, None) => {}
            }
            parts.push(InterpPart::Text { value: "\"".to_string() });
        }
    }

    match explicit_value {
        Some(v) => push_explicit_attr(&mut parts, "value", v),
        None => {
            if !value_is_nil {
                match (&value_lit, &value_ref) {
                    (Some(lit), _) => {
                        parts.push(InterpPart::Text {
                            value: format!(" value=\"{}\"", html_escape_static(lit)),
                        });
                    }
                    (None, Some(vref)) => {
                        parts.push(InterpPart::Expr {
                            expr: view_helpers_call("value_attr", vec![vref.clone()]),
                        });
                    }
                    (None, None) => {}
                }
            }
        }
    }

    if let Some(checked) = checked_bound {
        let cond = match explicit_checked {
            Some(opt_checked) => Expr::new(
                Span::synthetic(),
                ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::Or,
                    surface: crate::expr::BoolOpSurface::default(),
                    left: checked,
                    right: opt_checked,
                },
            ),
            None => checked,
        };
        parts.push(InterpPart::Expr {
            expr: Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond,
                    then_branch: lit_str(" checked=\"checked\"".to_string()),
                    else_branch: lit_str(String::new()),
                },
            ),
        });
    }
    append_attr_parts(&mut parts, &attr_opts);
    parts.push(InterpPart::Text { value: ">".to_string() });
    out.push(accumulator_append_call(string_interp(parts), ctx));
    out
}

/// Bare `<%= label_tag name[, content][, opts] %>` and the block form
/// (`<%= label_tag "tags[#{tag.tag}]" do %>…<% end %>`, filters page).
/// `<label for="SANITIZED(name)"[opts]>CONTENT</label>` — the for-attr
/// gets Rails' sanitize_to_id (identity for the settings page's plain
/// `:gravatar`-style names, so the replay-locked bytes hold; the
/// filters page's `tags[…]` names sanitize to match the checkbox ids
/// beside them). Blockless content comes from the second positional
/// (escaped); the block form splices its walked body. A blockless call
/// with NO content and a non-literal name stays on the runtime helper
/// (the humanized-default path; no corpus site).
pub(super) fn emit_label_tag(
    args: &[Expr],
    block: Option<&Expr>,
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    let (positional, opts) = split_args(args, false);
    let name = positional.first()?;
    let name_lit = match &*name.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let mut open: Vec<InterpPart> = Vec::new();
    open.push(InterpPart::Text { value: "<label for=\"".to_string() });
    match &name_lit {
        Some(lit) => open.push(InterpPart::Text { value: sanitize_to_id_static(lit) }),
        None => open.push(InterpPart::Expr {
            expr: view_helpers_call("sanitize_to_id", vec![to_s((*name).clone())]),
        }),
    }
    open.push(InterpPart::Text { value: "\"".to_string() });
    append_attr_parts(&mut open, &opts);
    open.push(InterpPart::Text { value: ">".to_string() });

    if let Some(block) = block {
        let ExprNode::Lambda { body, .. } = &*block.node else { return None };
        let mut out = vec![accumulator_append_call(string_interp(open), ctx)];
        out.extend(walk_body(body, &ctx.inlined()));
        out.push(accumulator_append_call(lit_str("</label>".to_string()), ctx));
        return Some(out);
    }

    let content = positional.get(1)?;
    let mut parts = open;
    match &*content.node {
        ExprNode::Lit { value: Literal::Str { value } } => {
            parts.push(InterpPart::Text { value: html_escape_static(value) })
        }
        _ => parts.push(InterpPart::Expr {
            expr: view_helpers_call("html_escape", vec![to_s((*content).clone())]),
        }),
    }
    parts.push(InterpPart::Text { value: "</label>".to_string() });
    Some(vec![accumulator_append_call(string_interp(parts), ctx)])
}

/// Compile-time mirror of the runtime `sanitize_to_id` (Rails: drop
/// "]", non-[-a-zA-Z0-9:.] → "_").
fn sanitize_to_id_static(name: &str) -> String {
    name.chars()
        .filter(|c| *c != ']')
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == ':' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The opening `<button …>` tag. Rails names the control `button` and
/// defaults its type to `submit` unless the caller gave one. Shared by
/// the inline form and the BLOCK form below so the two spellings can't
/// drift in their attribute rendering.
/// Rails builds the open tag as `{ "name" => "button", "type" =>
/// "submit" }.merge!(options.stringify_keys)` (actionview 8.1.3,
/// `form_tag_helper.rb:578`), and that ONE line decides two things this
/// used to get wrong, because Ruby's `merge!` keeps the RECEIVER's slot
/// for a key that already exists:
///
/// * a caller's `type:` REPLACES `"submit"` IN PLACE, so `type` renders
///   second however the caller ordered it. Appending options in caller
///   order gave campfire's `button_tag class: …, type: "submit"` the
///   markup `name="button" class="…" type="submit"` against Rails'
///   `name="button" type="submit" class="…"` — same attributes, wrong
///   order, invisible to a tag tally and visible to a byte compare.
/// * a caller's `name:` REPLACES `"button"` the same way. Appending it
///   emitted the attribute TWICE: campfire's sign-in button rendered
///   `<button name="button" … name="log_in">`, and a browser takes the
///   first, so that form posted `button=` where Rails posts `log_in=`.
///   A behaviour divergence, not a cosmetic one.
///
/// So the merge is MODELLED rather than approximated: seed the two
/// defaults, let a caller key overwrite its own slot, append the rest in
/// caller order.
pub(crate) fn button_open_parts(opts: &[(Expr, Expr)]) -> Vec<InterpPart> {
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let sym = |name: &str| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } },
        )
    };
    let mut merged: Vec<(Expr, Expr)> = vec![
        (sym("name"), lit_str("button".to_string())),
        (sym("type"), lit_str("submit".to_string())),
    ];
    let has_splat = opts.iter().any(|(k, _)| matches!(&*k.node, ExprNode::KeywordSplat { .. }));
    if has_splat {
        // When `**attrs` is splatted into `button_tag` / `form.button`, merge
        // at runtime over the `{ name: "button", type: "submit" }` defaults so
        // a splatted `type: "button"` or `name:` overrides the default instead
        // of emitting duplicate attributes.
        let mut expr_hash = Expr::new(
            Span::synthetic(),
            ExprNode::Hash { entries: merged, kwargs: false },
        );
        for (k, v) in opts {
            match &*k.node {
                ExprNode::KeywordSplat { value } => {
                    expr_hash = send(Some(expr_hash), "merge", vec![value.clone()], None, true);
                }
                _ => {
                    let single = Expr::new(
                        Span::synthetic(),
                        ExprNode::Hash { entries: vec![(k.clone(), v.clone())], kwargs: false },
                    );
                    expr_hash = send(Some(expr_hash), "merge", vec![single], None, true);
                }
            }
        }
        return vec![
            InterpPart::Text { value: "<button".to_string() },
            InterpPart::Expr { expr: view_helpers_call("render_attrs", vec![expr_hash]) },
            InterpPart::Text { value: ">".to_string() },
        ];
    }
    for (k, v) in opts {
        let slot = key_of(k).and_then(|name| {
            merged.iter().position(|(mk, _)| key_of(mk).as_deref() == Some(name.as_str()))
        });
        match slot {
            Some(i) => merged[i] = (k.clone(), v.clone()),
            None => merged.push((k.clone(), v.clone())),
        }
    }
    let mut parts: Vec<InterpPart> = vec![InterpPart::Text { value: "<button".to_string() }];
    append_attr_parts(&mut parts, &merged);
    parts.push(InterpPart::Text { value: ">".to_string() });
    parts
}

/// Inline-expand `<%= form.button(opts) do %> … <% end %>` — the BLOCK
/// form, where the button's label is template markup rather than a
/// string argument.
///
/// Campfire writes this everywhere a button holds an icon beside its
/// text, including the sign-in page and the message composer. Without
/// it the call falls past the form-builder dispatch (which matches
/// `block: None`) and survives into the emit as a literal
/// `form.button(…) do … end` with `form` unbound.
///
/// Same open/walk/close splice as the tag builder's block form: the
/// block body is template buffer ops, so it is WALKED against the outer
/// accumulator rather than captured.
pub(super) fn emit_form_builder_block_inline(
    binding: &FormBuilderBinding,
    kind: FormBuilderMethod,
    args: &[Expr],
    block: &Expr,
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    let ExprNode::Lambda { extra_params, params, body, .. } = &*block.node else {
        return None;
    };
    if !extra_params.is_empty() {
        return None;
    }
    let (positional, opts) = split_args(args, false);
    match kind {
        FormBuilderMethod::Button => {
            let mut out =
                vec![accumulator_append_call(string_interp(button_open_parts(opts.as_slice())), ctx)];
            let inner = ctx.with_locals(params.iter().map(|p| p.as_str().to_string()));
            out.extend(walk_body(body, &inner));
            out.push(accumulator_append_call(lit_str("</button>".to_string()), ctx));
            Some(out)
        }
        FormBuilderMethod::Label => {
            let Some(field_sym) = field_symbol(positional.first().copied()) else {
                if ctx.dynamic_form_fields
                    && let Some(field) = positional.first().copied()
                {
                    let rw = |e: &Expr| {
                        super::predicates::rewrite_predicates_in(
                            &super::walker::rewrite_helpers_in_expr(e, ctx),
                            ctx,
                        )
                    };
                    let literal_opts = Expr::new(
                        Span::synthetic(),
                        ExprNode::Hash {
                            entries: opts
                                .iter()
                                .map(|(k, v)| match &*k.node {
                                    ExprNode::KeywordSplat { value } => (
                                        Expr::new(k.span, ExprNode::KeywordSplat { value: rw(value) }),
                                        v.clone(),
                                    ),
                                    _ => (k.clone(), rw(v)),
                                })
                                .collect(),
                            kwargs: false,
                        },
                    );
                    let mut open_args = vec![
                        lit_str(binding.model_name.clone()),
                        lit_str(binding.id_prefix.clone()),
                        rw(field),
                    ];
                    if let Some(dyn_opts) = positional.get(2).copied().or_else(|| positional.get(1).copied()) {
                        open_args.push(rw(dyn_opts));
                        if !opts.is_empty() {
                            open_args.push(literal_opts);
                        }
                    } else {
                        open_args.push(literal_opts);
                    }
                    let mut out = Vec::new();
                    let mut wrap = [None, None];
                    if shows_errors(kind, binding, ctx) {
                        let seq = ctx.temp_seq.get();
                        ctx.temp_seq.set(seq + 1);
                        let var = |name: &str| Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(name) });
                        let (name, flag) = (format!("rh_field_name_{seq}"), format!("rh_field_errors_{seq}"));
                        let assign = |name: &str, value: Expr| Expr::new(
                            Span::synthetic(),
                            ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: Symbol::from(name) }, value },
                        );
                        out.push(assign(&name, send(Some(rw(field)), "to_s", vec![], None, false)));
                        let messages = send(Some(var(binding.record_var.as_str())), "error_messages_for", vec![var(&name)], None, true);
                        out.push(assign(&flag, where_there_is(&binding.record_var, send(Some(messages), "any?", vec![], None, false))));
                        open_args[2] = var(&name);
                        wrap = ["<div class=\"field_with_errors\">", "</div>"].map(|text| Some(Expr::new(Span::synthetic(), ExprNode::If {
                            cond: var(&flag),
                            then_branch: accumulator_append_call(lit_str(text.to_string()), ctx),
                            else_branch: super::nil_lit(),
                        })));
                    }
                    let [before, after] = wrap;
                    out.extend(before);
                    out.push(accumulator_append_call(view_helpers_call("form_builder_label_open", open_args), ctx));
                    let inner = ctx.with_locals(params.iter().map(|p| p.as_str().to_string()));
                    out.extend(walk_body(body, &inner));
                    out.push(accumulator_append_call(lit_str("</label>".to_string()), ctx));
                    out.extend(after);
                    return Some(out);
                }
                let (field, rest) = args.split_first()?;
                return Some(emit_field_named_at_render(field, true, binding, ctx, |name, ctx| {
                    let mut args = vec![name];
                    args.extend_from_slice(rest);
                    emit_form_builder_block_inline(binding, kind, &args, block, ctx).unwrap_or_default()
                }));
            };
            let mut parts = vec![InterpPart::Text { value: "<label".to_string() }];
            append_attr_parts(&mut parts, opts.as_slice());
            if !opts_have_key(opts.as_slice(), "for") {
                push_label_for_parts(&mut parts, binding, field_sym.as_str(), None);
            }
            parts.push(InterpPart::Text { value: ">".to_string() });
            let mut out = vec![accumulator_append_call(string_interp(parts), ctx)];
            let inner = ctx.with_locals(params.iter().map(|p| p.as_str().to_string()));
            out.extend(walk_body(body, &inner));
            out.push(accumulator_append_call(lit_str("</label>".to_string()), ctx));
            // Not the app's own `field_error_proc`: it takes one tag, and this one is written around a body.
            if ctx.i18n.field_error_proc_compiled() {
                return Some(out);
            }
            let mut out = wrap_field_errors(out, kind, positional.first().copied(), binding, ctx);
            // A child's record may be nil (`fields_for :card, nil`), and a label reads nothing else of it.
            if binding.model_name.contains('[')
                && let Some(ExprNode::Assign { value, .. }) = out.first_mut().map(|e| &mut *e.node)
            {
                *value = where_there_is(&binding.record_var, value.clone());
            }
            Some(out)
        }
        FormBuilderMethod::FieldsFor => {
            emit_fields_for(binding, &positional, opts.as_slice(), params, body, ctx)
        }
        FormBuilderMethod::CollectionCheckBoxes => emit_collection_check_boxes(args, Some(block), binding, ctx),
        // Lexxy's editor takes a block — its children, campfire's
        // `<lexxy-prompt>` for mentions. Trix's helper takes none.
        FormBuilderMethod::RichTextArea if ctx.lexxy && !binding.recordless => Some(emit_rich_text_area(
            positional.first().copied(),
            opts.as_slice(),
            binding,
            Some((params.as_slice(), body)),
            ctx,
        )),
        // Every other builder method is blockless in the corpus.
        _ => None,
    }
}

/// `form.fields_for :settings, obj do |settings_form| … end`.
///
/// Renders NO markup of its own — Rails' `fields_for` opens no tag and
/// closes none. What it does is bind a second FormBuilder whose object
/// name is `parent[nested]`, so every field inside names
/// `account[settings][x]` and ids `account_settings_x` (the bracket-to-
/// underscore step is `field_id`'s, transcribed from Rails).
///
/// The nested RECORD is the second positional when given, else Rails'
/// default — the parent object's reader of the same name. It is bound to
/// a synthesized local for the same reason `form_with` binds one: the
/// expression can be an arbitrary chain (`@account.settings`) and the
/// field-value reads want a plain Var to dispatch on.
///
/// GAP worth naming: a nested field with no explicit `value:` reads
/// `<record>.<field>`, and when the "record" is a `has_json` column that
/// object does not exist — the store's readers were flattened onto the
/// PARENT model (`account.settings_x`), so the local holds the raw JSON
/// String. campfire's only `fields_for` passes `value:` at every field,
/// so nothing in the corpus reaches that read; an app that does needs
/// the store-flattening to be taught about nested bindings, not a
/// workaround here.
/// [`child_fields`], whose runtime builder, where it has one, is numbered: the block around it may hand on one of its name.
fn emit_fields_for(
    binding: &FormBuilderBinding,
    positional: &[&Expr],
    opts: &[(Expr, Expr)],
    params: &[Symbol],
    body: &Expr,
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    fn assigns(e: &Expr, name: &Symbol) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Assign { target: super::LValue::Var { name: written, .. }, value }
            if written == name && matches!(&*value.node, ExprNode::Send { method, recv: Some(_), .. } if method.as_str() == "new"));
        e.node.for_each_child(&mut |c| found |= assigns(c, name));
        found
    }
    let mut out = child_fields(binding, positional, opts, params, body, ctx)?;
    let Some(param) = params.first().filter(|param| ctx.form_records.iter().any(|outer| outer.form_param == param.as_str())) else { return Some(out) };
    // From the builder on: the record and the options ahead of it are read on the outer one.
    if let Some(from) = out.iter().position(|e| assigns(e, param)) {
        let seq = ctx.temp_seq.get();
        ctx.temp_seq.set(seq + 1);
        let own = Symbol::from(format!("{}_builder{seq}", param.as_str()));
        out[from..].iter_mut().for_each(|e| renamed_var(e, param, &own));
    }
    Some(out)
}

fn child_fields(
    binding: &FormBuilderBinding,
    positional: &[&Expr],
    opts: &[(Expr, Expr)],
    params: &[Symbol],
    body: &Expr,
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    let nested = field_symbol(positional.first().copied())?;
    let nested_param = params
        .first()
        .cloned()
        .unwrap_or_else(|| Symbol::from(format!("{}_form", nested.as_str())));
    let nested_param_str = nested_param.as_str().to_string();

    let owner = binding.metadata_class(ctx);
    let nested_kind = owner.and_then(|owner| ctx.nested_attributes.get(&(owner.to_owned(), nested.as_str().to_owned())).copied());
    // Rails' `fields_for` reads the association only when the model accepts nested attributes for it; otherwise the
    // nested builder's object is nil (`Tags::Base#retrieve_object` finds no `@comment[article]`).
    // Only where no model of the app accepts nested attributes under this name: a parent class or a concern may.
    // Under a builder that holds nil, Rails' `nested_attributes_association?` asks nil, and the nested builder holds nil too.
    let unread = positional.get(1).is_none()
        && (binding.recordless
            || (owner.is_some()
                && nested_kind.is_none()
                && !ctx.nested_attributes.keys().any(|(_, name)| name == nested.as_str())));
    let record_expr = if unread {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
    } else { positional.get(1).map(|e| (*e).clone()).unwrap_or_else(|| {
        send(
            Some(Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: VarId(0), name: binding.record_var.clone() },
            )),
            nested.as_str(),
            Vec::new(),
            None,
            false,
        )
    }) };
    // Numbered inside a block of the same builder name, whose fields read its own record after this one.
    let record_var = if ctx.form_records.iter().any(|outer| outer.form_param == nested_param_str) {
        let seq = ctx.temp_seq.get();
        ctx.temp_seq.set(seq + 1);
        Symbol::from(format!("{nested_param_str}_record{seq}"))
    } else {
        Symbol::from(format!("{nested_param_str}_record"))
    };
    let mut out = vec![Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: super::LValue::Var { id: VarId(0), name: record_var.clone() },
            value: record_expr.clone(),
        },
    )];

    // Rails' `fields_for_with_nested_attributes` for a has_one/belongs_to the model accepts nested attributes for:
    // `parent[assoc_attributes]`, nothing for a nil association, and the record's hidden id when it is persisted.
    if nested_kind == Some(true) {
        return emit_nested_collection_fields(binding, nested, &nested_param, positional, opts, body, ctx);
    }
    let nested_attributes = nested_kind == Some(false);
    let model_name = if nested_attributes {
        format!("{}[{}_attributes]", binding.model_name, nested.as_str())
    } else {
        format!("{}[{}]", binding.model_name, nested.as_str())
    };
    // Rails' `fields_for` builds the parent's `builder:` again: an override runs on that object, as the form's do, and a
    // partial handed the nested builder gets it.
    // The options' index once, before the builder takes it: an overriding builder's own `index` reads it, as the stock
    // read below does.
    let (index_bind, index_value) = super::form_with::bind_builder_index(&nested_param_str, body.span.start, opts, &["index", "child_index"]);
    out.extend(index_bind.clone());
    let handed = index_bind.is_some().then(|| index_value.clone());
    if let Some(assign) = nested_builder_object(binding, &nested_param, &model_name, &record_var, body, handed) {
        out.push(assign);
    }
    let mut inner = ctx.with_locals([nested_param_str.clone()]);
    inner.form_records.push(FormBuilderBinding {
        overridden: if binding.builder.is_some() { binding.overridden.clone() } else { Default::default() },
        builder: binding.builder.clone(),
        form_param: nested_param_str.clone(),
        model_name: model_name.clone(),
        model_class: if unread {
            None
        } else if positional.get(1).is_some() {
            super::form_with::form_model_class(&record_expr, "", ctx)
        } else {
            binding.metadata_class(ctx).and_then(|owner| ctx.nested_record_classes
                .get(&(owner.to_owned(), nested.as_str().to_owned())).cloned())
        },
        record_var: record_var.clone(),
        // The parent's, unchanged: `form.submit`'s default text and the
        // `_method` override belong to the FORM, and `fields_for` opens
        // no form of its own.
        form_method_var: binding.form_method_var.clone(),
        id_prefix: binding.id_prefix.clone(),
        id_prefix_expr: binding.id_prefix_expr.clone(),
        recordless: (binding.recordless || unread) && positional.get(1).is_none(),
        may_be_falsy: false,
        child_counters: Default::default(),
    });
    let body = super::form_with::rewrite_form_object_reads(body, &nested_param_str, &record_var, &model_name);
    let body = if binding.overridden.contains("field_id") {
        body
    } else {
        super::form_with::rewrite_form_field_id_reads(
            &body,
            &nested_param_str,
            &binding.id_prefix,
            binding.id_prefix_expr.as_ref(),
            &model_name,
            ctx.dynamic_form_fields,
        )
    };
    let body = if binding.overridden.contains("index") {
        body
    } else {
        super::form_with::rewrite_form_index_reads(&body, &nested_param_str, &index_value)
    };
    let marked = nested_attributes.then(|| marked_body(&body, &nested_param, nested.as_str())).flatten();
    let mut fields = super::walk_counting(marked.as_ref().map_or(&body, |m| &m.body), &inner);
    if !nested_attributes {
        out.extend(fields);
        return Some(out);
    }
    let record_ref = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: record_var.clone() });
    let include_id = !opts.iter().any(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "include_id")
            && matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: false } })
    });
    if include_id
        && (marked.is_some() || !calls_hidden_id(&body, &nested_param_str))
        && let Some(nested_binding) = inner.form_records.last()
    {
        let id = lit_sym(Symbol::from("id"));
        let field = emit_hidden_field(Some(&id), &[], nested_binding, &inner);
        added_hidden_id(send(Some(record_ref()), "persisted?", Vec::new(), None, false), field, marked.as_ref(), &mut fields);
    }
    out.push(Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send(Some(record_ref()), "nil?", Vec::new(), None, false),
            then_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            else_branch: super::seq(fields),
        },
    ));
    Some(out)
}

/// `name` read as `with` in `e`, but in a block that binds it.
fn renamed_var(e: &mut Expr, name: &Symbol, with: &Symbol) {
    if matches!(&*e.node, ExprNode::Lambda { .. }) && crate::lower::nested_hidden_id::binds(e, name) {
        return;
    }
    let target = |target: &mut super::LValue| {
        if let super::LValue::Var { name: written, .. } = target
            && written == name
        {
            *written = with.clone();
        }
    };
    match &mut *e.node {
        ExprNode::Var { name: read, .. } if read == name => *read = with.clone(),
        ExprNode::Assign { target: written, .. } | ExprNode::OpAssign { target: written, .. } => target(written),
        ExprNode::MultiAssign { targets, .. } => targets.iter_mut().for_each(target),
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| renamed_var(c, name, with));
}

fn mentions_var(e: &Expr, name: &Symbol) -> bool {
    if matches!(&*e.node, ExprNode::Lambda { .. }) && crate::lower::nested_hidden_id::binds(e, name) {
        return false;
    }
    let mut found = matches!(&*e.node, ExprNode::Var { name: read, .. } if read == name);
    e.node.for_each_child(&mut |c| found |= mentions_var(c, name));
    found
}

/// The mark of a name its row tells, with the base's name in it, which translations are looked up by.
pub(super) fn row_mark(seq: usize, base: &str) -> String {
    format!("{FORMLESS_NAME_MARK}{seq}rowof{base}rowend")
}

/// A form's name as its translations know it: `paper` for a mark of [`row_mark`]'s.
fn translated_name(model_name: &str) -> std::borrow::Cow<'_, str> {
    let base = || {
        let start = model_name.find(FORMLESS_NAME_MARK)?;
        let (_, base) = model_name[start..].split_once("rowof")?;
        let (base, rest) = base.split_once("rowend[name]")?;
        Some(format!("{}{base}{rest}", &model_name[..start]))
    };
    base().map_or(model_name.into(), Into::into)
}

/// What stands for the name of a `fields_for` of its own that the page works out, followed by its number and `[name]`, or
/// `_name` in an `id`.
pub(super) const FORMLESS_NAME_MARK: &str = "rhformlessmark";

/// `fields_for "loan[cards_attributes][#{i}]", card do |f|` outside a form: fields named for the name, over the record.
pub(super) fn emit_formless_fields_for(span: Span, args: &[Expr], block: &Expr, ctx: &ViewCtx) -> Vec<Expr> {
    let refuse = |why: &str| {
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(span, None, Symbol::from("fields_for"), format!("`fields_for` outside a form: {why}")));
        vec![accumulator_append_call(lit_str(String::new()), ctx)]
    };
    // Not past `|f; x|` or `|f, *rest|`: the body is written in place, where the block's own names are the page's.
    let ExprNode::Lambda { params, extra_params, rest_param: None, block_param: None, block_locals, body, .. } = &*block.node else {
        return refuse("it needs a block that takes the builder alone");
    };
    let [param] = params.as_slice() else { return refuse("it needs a block that takes the builder alone") };
    // `{ |f| f.text_field :title }` answers its field, where a template's block writes it.
    let answered = matches!(&*body.node, ExprNode::Send { recv: Some(on), .. } if matches!(&*on.node, ExprNode::Var { name, .. } if name == param))
        .then(|| super::walker::shown_value(body.clone()));
    let body = answered.as_ref().unwrap_or(body);
    if !extra_params.is_empty() || !block_locals.is_empty() {
        return refuse("it needs a block that takes the builder alone");
    }
    if args.iter().any(|arg| matches!(&*arg.node, ExprNode::Hash { .. })) || args.len() > 2 {
        return refuse("an option (`index:`, `builder:` and the like) is not modeled");
    }
    let Some(first) = args.first() else { return refuse("it needs the name of its fields") };
    let ends = match &*first.node {
        ExprNode::StringInterp { parts } => parts.last().and_then(|part| match part {
            InterpPart::Text { value } => Some(value.clone()),
            InterpPart::Expr { .. } => None,
        }),
        _ => field_symbol(Some(first)).map(|name| name.as_str().to_string()),
    };
    // `"cards[]"` is numbered by the record: `cards[7][tag1]`.
    let numbered = ends.and_then(|end| ["[]]", "[]"].into_iter().find(|suffix| end.ends_with(suffix)));
    let class_of = |e: &Expr| match e.ty.as_ref().map(|ty| ty.peel_nilable()) {
        Some(crate::ty::Ty::Class { id, .. }) => Some(id.0.as_str().to_string()),
        _ => None,
    };
    let seq = ctx.temp_seq.get();
    ctx.temp_seq.set(seq + 1);
    let mark = format!("{FORMLESS_NAME_MARK}{seq}");
    // The name written out, the one the page works out, or the record's own.
    // A name with what an attribute must escape goes the way of one worked out, which is escaped.
    let plain = field_symbol(Some(first)).filter(|name| numbered.is_none() && !name.as_str().contains(['&', '<', '>', '"', '\'']));
    let (model_name, worked_out, record) = match (plain, args.get(1)) {
        (Some(name), record) => (name.as_str().to_string(), None, record),
        (None, None) if class_of(first).is_some() => {
            let Some(name) = class_of(first).and_then(|class| ctx.model_param_keys.get(&class).cloned()) else {
                return refuse("its first argument is neither a name nor a record of a known model");
            };
            (name, None, Some(first))
        }
        (None, record) if matches!(&*first.node, ExprNode::StringInterp { .. } | ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } }) || matches!(first.ty.as_ref(), Some(crate::ty::Ty::Str | crate::ty::Ty::Sym)) => {
            (format!("{mark}[name]"), Some(first.clone()), record)
        }
        _ => return refuse("its name is not known to be a String or a Symbol"),
    };
    let record = record.filter(|record| !matches!(&*record.node, ExprNode::Lit { value: Literal::Nil }));
    let there = record.is_some_and(|record| matches!(record.ty.as_ref(), Some(crate::ty::Ty::Class { .. })));
    // One worked out may be any variable's, but for one with a `[` in it.
    let bracketed = match &*first.node {
        ExprNode::StringInterp { parts } => parts.iter().any(|part| matches!(part, InterpPart::Text { value } if value.contains('['))),
        _ => field_symbol(Some(first)).is_some_and(|name| name.as_str().contains('[')),
    };
    let any_page_record = worked_out.is_some() && !bracketed && !(ctx.ivar_models.is_empty() && ctx.record_classes.is_empty());
    // Where the record is that variable, nil is what Rails finds there too.
    let reads_it = record.is_some_and(|record| match &*record.node {
        ExprNode::Ivar { name } => name.as_str() == model_name,
        ExprNode::Var { name, .. } => ctx.reads_ivar(name.as_str(), &model_name),
        _ => false,
    });
    if !there && !reads_it && (record.is_none() && worked_out.is_some() && !bracketed || any_page_record || ctx.ivar_models.contains_key(&model_name) || ctx.record_classes.contains_key(&model_name)) {
        return refuse("without a record it reads the page's variable of that name, which is not modeled");
    }
    let var = |name: &str| Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(name) });
    let assign = |name: &str, value: Expr| Expr::new(Span::synthetic(), ExprNode::Assign {
        target: super::LValue::Var { id: VarId(0), name: Symbol::from(name) },
        value,
    });
    let grounded = |e: &Expr| super::predicates::rewrite_predicates_in(&super::walker::rewrite_helpers_in_expr(e, ctx), ctx);
    let form_param = param.as_str().to_string();
    // Numbered: a `fields_for` inside this one may name its builder the same.
    let record_var = Symbol::from(format!("{form_param}_record{seq}"));
    // The fields' name, where it is not the builder's: `f.object_name` and `f.field_id` keep the one given.
    let fields_name = if numbered.is_some() { format!("{mark}own[name]") } else { model_name.clone() };
    if numbered.is_some() {
        let mut handed = body.clone();
        raise_where_handed(&mut handed, &form_param);
        if handed != *body {
            return refuse("a builder named by a name that ends in `[]` is handed to a partial, which has one name for its fields and its builder");
        }
    }
    let method_var = Symbol::from(format!("{form_param}_method{seq}"));
    let written = |body: &Expr, recordless: bool| {
        let mut inner = ctx.with_locals([form_param.clone(), record_var.as_str().to_string()]);
        inner.form_records.push(FormBuilderBinding {
            overridden: Default::default(),
            builder: None,
            form_param: form_param.clone(),
            model_name: fields_name.clone(),
            model_class: record.and_then(|record| super::form_with::form_model_class(record, "", ctx)),
            record_var: record_var.clone(),
            form_method_var: method_var.clone(),
            id_prefix: String::new(),
            id_prefix_expr: None,
            recordless,
            may_be_falsy: false,
            child_counters: Default::default(),
        });
        let nil = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
        let body = super::form_with::rewrite_form_object_reads(body, &form_param, &record_var, &model_name);
        let body = super::form_with::rewrite_form_field_id_reads(&body, &form_param, "", None, &model_name, ctx.dynamic_form_fields);
        let body = super::form_with::rewrite_form_index_reads(&body, &form_param, &nil);
        let mut fields = super::walk_counting(&body, &inner);
        if fields.iter().any(|e| mentions_var(e, &method_var)) {
            let method = |name: &str| lit_sym(Symbol::from(name));
            let given = if recordless {
                method("post")
            } else {
                Expr::new(Span::synthetic(), ExprNode::If {
                    cond: send(Some(var(record_var.as_str())), "persisted?", vec![], None, false),
                    then_branch: method("patch"),
                    else_branch: method("post"),
                })
            };
            fields.insert(0, assign(method_var.as_str(), given));
        }
        // What is left of the builder is the object: a partial or a helper it is handed to.
        if fields.iter().any(|e| mentions_var(e, param)) {
            let mut binding = inner.form_records.pop()?;
            binding.builder = Some(Expr::new(Span::synthetic(), ExprNode::Const { path: ["ActionView", "Helpers", "FormBuilder"].map(Symbol::from).to_vec() }));
            if !ctx.dynamic_form_fields {
                return None;
            }
            fields.insert(0, nested_builder_object(&binding, param, &model_name, &record_var, &body, None)?);
            // Numbered as the record is: the block around this one may hand on a builder of the same name.
            let own = Symbol::from(format!("{form_param}_builder{seq}"));
            fields.iter_mut().for_each(|e| renamed_var(e, param, &own));
        }
        Some(fields)
    };
    const HANDED: &str = "its builder is handed to another call, which takes Rails' FormBuilder object, carried by the Ruby family's runtime only";
    let mut out = vec![assign(record_var.as_str(), record.map_or_else(|| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), grounded))];
    // Rails writes the fields of a nil record without values.
    let fields = if there || record.is_none() {
        written(body, record.is_none())
    } else {
        // A partial's fields are written once, for a record: where nil gets to one, it raises and says why.
        let mut stopped = body.clone();
        raise_where_handed(&mut stopped, &form_param);
        written(&stopped, true).zip(written(body, false)).map(|(without, with)| vec![Expr::new(Span::synthetic(), ExprNode::If {
            cond: send(Some(var(record_var.as_str())), "nil?", vec![], None, false),
            then_branch: super::seq(without),
            else_branch: super::seq(with),
        })])
    };
    let Some(fields) = fields else { return refuse(HANDED) };
    let mut fields = fields;
    if let Some(name) = worked_out {
        let (given, attr, id) = (format!("rh_formless_name_{seq}"), format!("rh_formless_attr_{seq}"), format!("rh_formless_id_{seq}"));
        for statement in &mut fields {
            mark_text(statement, &format!("{mark}[name]"), &var(&given), &var(&attr));
            mark_text(statement, &format!("{mark}_name"), &var(&id), &var(&id));
        }
        let (own, own_attr, own_id, number) =
            (format!("rh_formless_own_{seq}"), format!("rh_formless_own_attr_{seq}"), format!("rh_formless_own_id_{seq}"), format!("rh_formless_number_{seq}"));
        if numbered.is_some() {
            for statement in &mut fields {
                mark_text(statement, &format!("{mark}own[name]"), &var(&own), &var(&own_attr));
                mark_text(statement, &format!("{mark}own_name"), &var(&own_id), &var(&own_id));
            }
        }
        // The name, the record, then what is made of the name: the record's expression may write to it.
        out.insert(0, assign(&given, send(Some(grounded(&name)), "to_s", vec![], None, false)));
        if let Some(suffix) = numbered {
            // `Tags::Base`: the name less its `[]`, and the record's `to_param`, which a new one has none of.
            let text = |parts: Vec<InterpPart>| string_interp(parts);
            let read = |name: &str| InterpPart::Expr { expr: var(name) };
            let lit = |value: &str| InterpPart::Text { value: value.to_string() };
            let base = send(Some(var(&given)), "delete_suffix", vec![lit_str(suffix.to_string())], None, true);
            let base = if suffix == "[]]" { text(vec![InterpPart::Expr { expr: base }, lit("]")]) } else { base };
            let param = send(Some(send(Some(var(record_var.as_str())), "to_param", vec![], None, false)), "to_s", vec![], None, false);
            let param = if there {
                param
            } else {
                Expr::new(Span::synthetic(), ExprNode::If {
                    cond: send(Some(var(record_var.as_str())), "nil?", vec![], None, false),
                    // As `FormBuilder.new` does: there is nothing to number by.
                    then_branch: send(None, "raise", vec![
                        Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ArgumentError")] }),
                        lit_str("object[] naming but object param and @object var don't exist or don't respond to to_param: nil".to_string()),
                    ], None, true),
                    else_branch: param,
                })
            };
            out.push(assign(&own, base));
            out.push(assign(&number, param));
            // Not the id of the whole name: a record without a number leaves its place in it, `cards__tag1`.
            let escaped = |name: &str| view_helpers_call("html_escape", vec![var(name)]);
            out.push(assign(&own_id, text(vec![
                InterpPart::Expr { expr: view_helpers_call("object_name_id", vec![var(&own)]) },
                lit("_"),
                InterpPart::Expr { expr: escaped(&number) },
            ])));
            out.push(assign(&own, text(vec![read(&own), lit("["), read(&number), lit("]")])));
            out.push(assign(&own_attr, escaped(&own)));
        } else {
            // Not written as if it named fields: what Rails makes of these two is not modeled.
            let or = |left: Expr, right: Expr| Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left, right });
            let ends = |with: &str| send(Some(var(&given)), "end_with?", vec![lit_str(with.to_string())], None, true);
            let unnamed = or(or(send(Some(var(&given)), "empty?", vec![], None, false), ends("[]")), ends("[]]"));
            let error = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ArgumentError")] });
            out.push(Expr::new(Span::synthetic(), ExprNode::If {
                cond: unnamed,
                then_branch: send(None, "raise", vec![error, lit_str("fields_for outside a form: an empty name, or one that ends in `[]`, is not supported".to_string())], None, true),
                else_branch: super::nil_lit(),
            }));
        }
        out.push(assign(&attr, view_helpers_call("html_escape", vec![var(&given)])));
        out.push(assign(&id, view_helpers_call("object_name_id", vec![var(&given)])));
    }
    out.extend(fields);
    out
}

/// The index a nested child's names carry while its fields are written (`parent[assoc_attributes][<here>][field]`),
/// replaced by the child's index once they are, and what an `id` makes of it: its `+` tells the two apart.
const CHILD_INDEX_MARK: &str = "rhnestedchild+indexmark";
const CHILD_INDEX_ID_MARK: &str = "rhnestedchild_indexmark";

/// Whether a builder's names hold a mark: what stands there is known when the page is written.
pub(super) fn named_when_run(model_name: &str) -> bool {
    model_name.contains(CHILD_INDEX_MARK) || model_name.contains(BUILDER_NAME_MARK) || model_name.contains(FORMLESS_NAME_MARK)
}

/// Rails' `fields_for_with_nested_attributes` for a has_many: each child of the association (or the one record or
/// collection given) under `parent[assoc_attributes][i]`, `i` the explicit `child_index:` or the builder's count,
/// with the persisted child's hidden id after its fields.
fn emit_nested_collection_fields(
    binding: &FormBuilderBinding,
    nested: Symbol,
    nested_param: &Symbol,
    positional: &[&Expr],
    opts: &[(Expr, Expr)],
    body: &Expr,
    ctx: &ViewCtx,
) -> Option<Vec<Expr>> {
    let var = |name: &str| Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(name) });
    let param = nested_param.as_str();
    let record_var = Symbol::from(format!("{param}_record"));
    let children = match positional.get(1) {
        // One record given is that child alone; a collection given is the children.
        Some(given) if matches!(given.ty.as_ref().map(|t| t.peel_nilable()), Some(crate::ty::Ty::Class { .. })) => {
            Expr::new(Span::synthetic(), ExprNode::Array { elements: vec![(*given).clone()], style: Default::default() })
        }
        Some(given) => (*given).clone(),
        None => send(Some(var(binding.record_var.as_str())), nested.as_str(), Vec::new(), None, false),
    };
    let opt = |key: &str| opts.iter().find_map(|(k, v)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key).then_some(v));
    let include_id = !opt("include_id").is_some_and(|v| matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: false } }));
    // Not the block's own counter: Rails counts on the parent builder (its depth, as names repeat) per association.
    let depth = ctx.form_records.iter().rposition(|b| b.form_param == binding.form_param).unwrap_or(ctx.form_records.len());
    let counter = format!("rh_{}{depth}_{}_index", binding.form_param, nested.as_str());
    let child_index = format!("rh_{param}_child_index");
    let mut out = Vec::new();
    {
        let mut counters = binding.child_counters.borrow_mut();
        if !counters.contains(&counter) {
            counters.push(counter.clone());
        }
    }
    let model_name = format!("{}[{}_attributes][{CHILD_INDEX_MARK}]", binding.model_name, nested.as_str());
    let mut inner = ctx.with_locals([param.to_string(), record_var.as_str().to_string()]);
    inner.form_records.push(FormBuilderBinding {
        overridden: if binding.builder.is_some() { binding.overridden.clone() } else { Default::default() },
        builder: binding.builder.clone(),
        form_param: param.to_string(),
        model_name: model_name.clone(),
        model_class: binding.metadata_class(ctx).and_then(|owner| ctx.nested_record_classes.get(&(owner.to_owned(), nested.as_str().to_owned())).cloned()),
        record_var: record_var.clone(),
        form_method_var: binding.form_method_var.clone(),
        id_prefix: binding.id_prefix.clone(),
        id_prefix_expr: binding.id_prefix_expr.clone(),
        recordless: false,
        may_be_falsy: false,
        child_counters: Default::default(),
    });
    let body = super::form_with::rewrite_form_object_reads(body, param, &record_var, &model_name);
    let body = if binding.overridden.contains("field_id") {
        body
    } else {
        super::form_with::rewrite_form_field_id_reads(
            &body,
            param,
            &binding.id_prefix,
            binding.id_prefix_expr.as_ref(),
            &model_name,
            ctx.dynamic_form_fields,
        )
    };
    let tag = body.span.start;
    let assign = |name: &str, value: Expr| Expr::new(Span::synthetic(), ExprNode::Assign {
        target: super::LValue::Var { id: VarId(0), name: Symbol::from(name) },
        value,
    });
    let bump = || Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![
        assign(&counter, send(Some(var(&counter)), "+", vec![Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: 1 } })], None, false)),
        var(&counter),
    ] });
    // Not evaluated per child: Rails reads the options Hash once, and counts a child whose `child_index:` is falsy.
    let raw = format!("rh_{param}_raw{tag}");
    let (index_bind, index_given) = super::form_with::bind_builder_index(param, tag, opts, &["index"]);
    let key_at = |key: &str| opts.iter().position(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key));
    // Not `child_index:` first whatever was written: the two options run in the order the call gives them.
    let index_first = matches!((key_at("index"), key_at("child_index")), (Some(i), Some(c)) if i < c);
    if index_first {
        out.extend(index_bind.clone());
    }
    let raw_value = match opt("child_index") {
        Some(explicit) => {
            let given = format!("rh_{param}_given{tag}");
            out.push(assign(&given, explicit.clone()));
            Expr::new(Span::synthetic(), ExprNode::If { cond: var(&given), then_branch: var(&given), else_branch: bump() })
        }
        None => bump(),
    };
    if !index_first {
        out.extend(index_bind.clone());
    }
    let child_index_var = format!("rh_{param}_child{tag}");
    let body = if binding.overridden.contains("index") {
        body
    } else {
        super::form_with::rewrite_form_index_reads(&body, param, &var(&child_index_var))
    };
    let mut loop_body = vec![
        assign(&raw, raw_value),
        assign(&child_index, send(Some(var(&raw)), "to_s", Vec::new(), None, false)),
    ];
    // Only an index the page gives can hold what an attribute must not: the count is digits.
    let given_index = opt("child_index").is_some();
    let (child_attr, child_id) = if given_index {
        let (attr, id) = (format!("rh_{param}_child_attr"), format!("rh_{param}_child_id"));
        loop_body.push(assign(&attr, view_helpers_call("html_escape", vec![var(&child_index)])));
        loop_body.push(assign(&id, view_helpers_call("object_name_part", vec![var(&child_index)])));
        (var(&attr), var(&id))
    } else {
        (var(&child_index), var(&child_index))
    };
    // Not the counter itself: the child's fields may draw another child of the same association, which counts on.
    // A falsy `index:` falls through to the child index, as Rails' `options[:index] || options[:child_index]`.
    let value = if index_bind.is_some() {
        Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: index_given, right: var(&raw) },
        )
    } else {
        var(&raw)
    };
    loop_body.push(assign(&child_index_var, value));
    let model_name_for_object = format!("{}[{}_attributes][{CHILD_INDEX_MARK}]", binding.model_name, nested.as_str());
    let builder_object = nested_builder_object(binding, nested_param, &model_name_for_object, &record_var, &body, Some(var(&child_index_var)));
    let marked = marked_body(&body, nested_param, nested.as_str());
    let mut fields = walk_body(marked.as_ref().map_or(&body, |m| &m.body), &inner);
    if include_id
        && (marked.is_some() || !calls_hidden_id(&body, param))
        && let Some(nested_binding) = inner.form_records.last()
    {
        let id = lit_sym(Symbol::from("id"));
        let field = emit_hidden_field(Some(&id), &[], nested_binding, &inner);
        added_hidden_id(send(Some(var(record_var.as_str())), "persisted?", Vec::new(), None, false), field, marked.as_ref(), &mut fields);
    }
    if let Some(object) = builder_object {
        fields.insert(0, object);
    }
    for f in &mut fields {
        mark_text(f, CHILD_INDEX_MARK, &var(&child_index), &child_attr);
        mark_text(f, CHILD_INDEX_ID_MARK, &child_id, &child_id);
    }
    loop_body.extend(fields);
    let lambda = Expr::new(
        Span::synthetic(),
        ExprNode::Lambda {
            extra_params: Vec::new(),
            rest_param: None,
            params: vec![record_var],
            block_param: None,
            block_locals: Vec::new(),
            body: super::seq(loop_body),
            block_style: crate::expr::BlockStyle::Do,
        },
    );
    out.push(send(Some(children), "each", Vec::new(), Some(lambda), false));
    Some(out)
}

/// `<param> = <builder>.new("<name>", <record>, ActionView::Base.new, { namespace: … })` for a `fields_for` whose
/// builder must be an object: the form's overriding `builder:`, or Rails' own when the body hands it to a partial.
fn nested_builder_object(binding: &FormBuilderBinding, param: &Symbol, model_name: &str, record_var: &Symbol, body: &Expr, index: Option<Expr>) -> Option<Expr> {
    let class = binding.builder.clone().or_else(|| {
        hands_to_render(body, param.as_str()).then(|| {
            Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("Helpers"), Symbol::from("FormBuilder")] })
        })
    })?;
    let template = send(Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("Base")] })), "new", Vec::new(), None, false);
    let args = vec![
        lit_str(model_name.to_string()),
        Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: record_var.clone() }),
        template,
        // Rails' `fields_for` hands the nested builder the form's `namespace:`, and a has_many child its index as
        // `child_index:` (not `index:`, which the builder adds to every field name), for a builder's own `index`.
        // Forms built by `form_with` also default `allow_method_names_outside_object: true`.
        Expr::new(Span::synthetic(), ExprNode::Hash {
            entries: (!binding.id_prefix.is_empty())
                .then(|| (lit_sym(Symbol::from("namespace")), lit_str(binding.id_prefix.clone())))
                .into_iter()
                .chain(index.map(|i| (lit_sym(Symbol::from("child_index")), i)))
                .chain(std::iter::once((
                    lit_sym(Symbol::from("allow_method_names_outside_object")),
                    Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
                )))
                .collect(),
            kwargs: false,
        }),
    ];
    Some(Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: super::LValue::Var { id: VarId(0), name: param.clone() },
            value: send(Some(class), "new", args, None, true),
        },
    ))
}

/// Whether a `render` hands a builder's names beside it (`ingest::form_partial_record`).
pub(crate) fn hands_names(render: &Expr) -> bool {
    fn named(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Hash { entries, .. } => entries.iter().any(|(k, v)| {
                // Beside the builder it names, not any local spelled so.
                matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                    if value.as_str().strip_prefix("__").and_then(|n| n.strip_suffix("_name")).is_some_and(|form| {
                        entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == form))
                    }))
                    || named(v)
            }),
            _ => false,
        }
    }
    matches!(&*render.node, ExprNode::Send { args, .. } if args.iter().any(named))
}

/// Each `render` that hands the builder `param` on with its names, as a `raise` in its place.
fn raise_where_handed(e: &mut Expr, param: &str) {
    let name = Symbol::from(param);
    if matches!(&*e.node, ExprNode::Lambda { .. }) && crate::lower::nested_hidden_id::binds(e, &name) {
        return;
    }
    if matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "render"
        && hands_names(e)
        && args.iter().any(|a| holds_builder(a, param)))
    {
        let error = Expr::new(e.span, ExprNode::Const { path: vec![Symbol::from("ArgumentError")] });
        let why = lit_str("fields_for outside a form: its builder is handed to a partial, which needs a record and got nil".to_string());
        *e = send(None, "raise", vec![error, why], None, true);
        return;
    }
    e.node.for_each_child_mut(&mut |c| raise_where_handed(c, param));
}

/// `cf: cf`, or `locals: { cf: cf }`: the builder itself, not `cf.object`.
pub(super) fn holds_builder(e: &Expr, param: &str) -> bool {
    match &*e.node {
        ExprNode::Var { name, .. } => name.as_str() == param,
        ExprNode::Hash { entries, .. } => entries.iter().any(|(_, v)| holds_builder(v, param)),
        _ => false,
    }
}

/// Whether a block hands its builder to a `render` (`render "poll_fields", f: poll_form`).
fn hands_to_render(body: &Expr, param: &str) -> bool {
    let mut found = false;
    fn walk(e: &Expr, param: &str, found: &mut bool) {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node
            && method.as_str() == "render"
            && args.iter().any(|a| holds_builder(a, param))
            // One that hands the names is bound without the object.
            && !hands_names(e)
        {
            *found = true;
        }
        e.node.for_each_child(&mut |c| walk(c, param, found));
    }
    walk(body, param, &mut found);
    found
}

/// What stands for the names a partial's caller hands it (`__<form>_name`) while its fields are written, and what that
/// becomes in an `id`, where a `[` is a `_` and a `]` nothing.
pub(super) const BUILDER_NAME_MARK: &str = "rhbuildermark[name]";
pub(super) const BUILDER_ID_MARK: &str = "rhbuildermark_name";

/// `value` for `mark` in every string under `e`: `escaped` in one that writes markup, or is written into one.
pub(super) fn mark_text(e: &mut Expr, mark: &str, value: &Expr, escaped: &Expr) {
    mark_text_in(e, mark, value, escaped, false);
}

fn mark_text_in(e: &mut Expr, mark: &str, value: &Expr, escaped: &Expr, inside: bool) {
    let markup = match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => inside || value.contains("=\""),
        ExprNode::StringInterp { parts } => {
            inside || parts.iter().any(|p| matches!(p, InterpPart::Text { value } if value.contains("=\"")))
        }
        // The value of one of these is the value of what is in it; a call takes its arguments as they are.
        ExprNode::If { .. } | ExprNode::BoolOp { .. } | ExprNode::Seq { .. } => inside,
        _ => false,
    };
    e.node.for_each_child_mut(&mut |c| mark_text_in(c, mark, value, escaped, markup));
    // A rich text editor's `dom_id` suffix, which is a Symbol.
    if let ExprNode::Lit { value: Literal::Sym { value: name } } = &*e.node
        && name.as_str().contains(mark)
    {
        let mut text = Expr::new(e.span, ExprNode::Lit { value: Literal::Str { value: name.as_str().to_string() } });
        mark_text_in(&mut text, mark, value, escaped, false);
        *e = send(Some(text), "to_sym", Vec::new(), None, false);
        return;
    }
    let index = if markup { escaped } else { value };
    let split = |text: &str| -> Vec<InterpPart> {
        let mut parts = Vec::new();
        for (i, piece) in text.split(mark).enumerate() {
            if i > 0 {
                parts.push(InterpPart::Expr { expr: index.clone() });
            }
            if !piece.is_empty() {
                parts.push(InterpPart::Text { value: piece.to_string() });
            }
        }
        parts
    };
    match &mut *e.node {
        ExprNode::Lit { value: Literal::Str { value } } if value.contains(mark) => {
            let parts = split(value);
            *e = Expr::new(e.span, ExprNode::StringInterp { parts });
        }
        ExprNode::StringInterp { parts } if parts.iter().any(|p| matches!(p, InterpPart::Text { value } if value.contains(mark))) => {
            let old = std::mem::take(parts);
            for p in old {
                match p {
                    InterpPart::Text { value } if value.contains(mark) => parts.extend(split(&value)),
                    other => parts.push(other),
                }
            }
        }
        _ => {}
    }
}

/// The body with its marks, where it writes the id under a condition.
fn marked_body(body: &Expr, param: &Symbol, assoc: &str) -> Option<crate::lower::nested_hidden_id::Marked> {
    if !crate::lower::nested_hidden_id::conditional(body, param) {
        return None;
    }
    let marked = crate::lower::nested_hidden_id::mark(body, param);
    // Here too: the analysis reports it only where it knows the form's model.
    if marked.is_none() {
        crate::emit::diagnostics::push(crate::lower::nested_hidden_id::refusal(body.span, assoc));
    }
    marked
}

/// `if <record>.persisted? && !wrote && shown`: the id Rails adds, with the locals that decide it started before the fields.
fn added_hidden_id(persisted: Expr, id_field: Vec<Expr>, marked: Option<&crate::lower::nested_hidden_id::Marked>, fields: &mut Vec<Expr>) {
    let and = |left: Expr, right: Expr| {
        let mut both = Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: Default::default(), left, right });
        both.ty = Some(crate::ty::Ty::Bool);
        both
    };
    let local = |name: &Symbol| {
        let mut read = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: name.clone() });
        read.ty = Some(crate::ty::Ty::Bool);
        read
    };
    let mut cond = persisted;
    if let Some(marked) = marked {
        fields.insert(0, crate::lower::nested_hidden_id::set(&marked.wrote, false));
        let mut unwritten = send(Some(local(&marked.wrote)), "!", Vec::new(), None, false);
        unwritten.ty = Some(crate::ty::Ty::Bool);
        cond = and(cond, unwritten);
        if let Some(shown) = &marked.shown {
            fields.insert(0, crate::lower::nested_hidden_id::set(shown, false));
            cond = and(cond, local(shown));
        }
    }
    fields.push(Expr::new(
        Span::synthetic(),
        ExprNode::If { cond, then_branch: super::seq(id_field), else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }) },
    ));
}

/// Whether a `fields_for` body writes the record's id itself (`f.hidden_field :id`), which Rails then does not repeat.
fn calls_hidden_id(body: &Expr, param: &str) -> bool {
    let mut found = false;
    fn walk(e: &Expr, param: &str, found: &mut bool) {
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node
            && method.as_str() == "hidden_field"
            && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == param)
            && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { value } }) if value.as_str() == "id")
        {
            *found = true;
        }
        e.node.for_each_child(&mut |c| walk(c, param, found));
    }
    walk(body, param, &mut found);
    found
}

fn button_text<'a>(positional: &[&'a Expr]) -> Option<&'a Expr> {
    positional.first().copied().filter(|text| !matches!(&*text.node, ExprNode::Lit { value: Literal::Nil }))
}

fn emit_button(
    text: Option<&Expr>,
    opts: &[(Expr, Expr)],
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let mut parts = button_open_parts(opts);
    if let Some(t) = text {
        // `raw("Fetch&nbsp;Title")` content is html_safe by contract —
        // unwrap and emit verbatim (a literal folds to static text)
        // instead of double-escaping the entities.
        if let Some(inner) = raw_call_arg(t) {
            if let ExprNode::Lit { value: Literal::Str { value } } = &*inner.node {
                parts.push(InterpPart::Text { value: value.clone() });
            } else {
                parts.push(InterpPart::Expr { expr: to_s(inner.clone()) });
            }
        } else if let Some(safe) = super::walker::safe_buffer_value(t, ctx) {
            parts.push(InterpPart::Expr { expr: to_s(safe) });
        } else {
            parts.push(InterpPart::Expr {
                expr: view_helpers_call("html_escape", vec![to_s(t.clone())]),
            });
        }
    }
    parts.push(InterpPart::Text { value: "</button>".to_string() });
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// The argument of a `raw(...)` call — bare or already
/// ViewHelpers-prefixed (the walker may rewrite helper calls before
/// this classifier sees them).
fn raw_call_arg(e: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*e.node else {
        return None;
    };
    if method.as_str() != "raw" || args.len() != 1 {
        return None;
    }
    match recv {
        None => Some(&args[0]),
        Some(r) => matches!(&*r.node, ExprNode::Const { path }
            if path.last().is_some_and(|s| s.as_str() == "ViewHelpers"))
        .then(|| &args[0]),
    }
}

/// `<input type="<ty>" …>` — the text_field shape with a different
/// `type` (url_field / email_field).
fn emit_typed_input_field(
    ty: &str,
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let value = record_value_attr(binding, &field_sym, ctx);
    let parts = text_field_parts(ty, opts, Some(value), binding, field_sym.as_str());
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// `<input type="color" …>` — Rails' `Tags::ColorField`, which always
/// writes a value: an explicit `value:` as given, else the record's
/// value lowercased when it holds `#` and six hex digits, else
/// `#000000` (`validate_color_string`). A `value:` that is nil at
/// render falls back to the record (`options["value"] ||= …`).
fn emit_color_field(
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field_str = field_sym.as_str();
    let opts = &default_type_opt(opts, "color");
    let mut parts = vec![InterpPart::Text { value: "<input".to_string() }];
    // A String literal `value:` stays an ordinary attribute; any other is
    // decided at render.
    let literal = |v: &Expr| matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } });
    let value_pos = value_opt_position(opts);
    match value_pos {
        Some(i) if literal(&opts[i].1) => append_attr_parts(&mut parts, opts),
        _ => {
            let record = field_value_read(binding, field_sym.clone(), ctx);
            let attr = match value_pos.map(|i| &opts[i].1) {
                Some(v) if !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }) => {
                    view_helpers_call("color_field_value_attr", vec![v.clone(), record])
                }
                _ => view_helpers_call("color_value_attr", vec![record]),
            };
            append_attrs_with_value(&mut parts, opts, value_pos, attr);
        }
    }
    if !opts_have_key(opts, "size")
        && let Some(max) = opt_value(opts, "maxlength")
    {
        super::attr_parts::push_escaped_attr(&mut parts, "size", &max);
    }
    push_input_tail(&mut parts, "color", None, binding, field_str, opts);
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

fn value_opt_position(opts: &[(Expr, Expr)]) -> Option<usize> {
    opts.iter().position(|(k, _)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "value")
    })
}

/// The options with a computed ` value="…"` part where the caller's
/// `value:` stood, or after them: Rails assigns `options["value"]`, and
/// a Hash keeps an assigned key where it was.
fn append_attrs_with_value(parts: &mut Vec<InterpPart>, opts: &[(Expr, Expr)], at: Option<usize>, value: Expr) {
    match at {
        Some(i) => {
            append_attr_parts(parts, &opts[..i]);
            parts.push(InterpPart::Expr { expr: value });
            append_attr_parts(parts, &opts[i + 1..]);
        }
        None => {
            append_attr_parts(parts, opts);
            parts.push(InterpPart::Expr { expr: value });
        }
    }
}

/// `<input type="datetime-local" …>` — Rails' `Tags::DatetimeLocalField`, and the other `Tags::DatetimeField`s by `kind`.
/// A String literal `value:` is written as given and `value: nil` writes
/// none; with no `value:`, a datetime or date column's value is formatted
/// `%Y-%m-%dT%T` (`datetime_local_value_attr`) and a string column's is
/// written as given. Analyze refuses the rest (`datetime_local_refusal`).
fn emit_temporal_field(
    kind: &str,
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field_str = field_sym.as_str();
    let opts = &default_type_opt(opts, kind);
    let mut parts = vec![InterpPart::Text { value: "<input".to_string() }];
    let attr = |name: &str, value: Expr| view_helpers_call("temporal_attr", vec![lit_str(name.to_string()), lit_str(kind.to_string()), value]);
    // A date or a time given for one of these is formatted in its place; a String is written as given.
    for (k, v) in opts {
        match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } }
                if matches!(value.as_str(), "value" | "min" | "max") && crate::lower::view::is_temporal(v.ty.as_ref()) =>
            {
                parts.push(InterpPart::Expr { expr: attr(value.as_str(), v.clone()) });
            }
            ExprNode::Lit { value: Literal::Sym { value } }
                if matches!(value.as_str(), "min" | "max") && crate::analyze::reparsed_bound(kind, v) =>
            {
                parts.push(InterpPart::Expr {
                    expr: view_helpers_call("temporal_bound_attr", vec![lit_str(value.as_str().to_string()), lit_str(kind.to_string()), v.clone()]),
                });
            }
            _ => append_attr_parts(&mut parts, &[(k.clone(), v.clone())]),
        }
    }
    if value_opt_position(opts).is_none() {
        let is_time = ctx
            .time_columns
            .get(binding.metadata_class(ctx).unwrap_or(""))
            .is_some_and(|names| names.contains(field_str));
        let read = field_value_read(binding, field_sym.clone(), ctx);
        let value = if is_time && kind == "datetime-local" {
            view_helpers_call("datetime_local_value_attr", vec![read])
        } else if is_time {
            attr("value", read)
        } else {
            view_helpers_call("optional_value_attr", vec![read])
        };
        parts.push(InterpPart::Expr { expr: value });
    }
    push_input_tail(&mut parts, kind, None, binding, field_str, opts);
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// `form.time_select :starts_at, { default: { hour: 9 } }, { class: "x" }` as Rails' `Tags::TimeSelect` renders it:
/// `ViewHelpers.time_select_html` writes the record's date as three hidden fields and its hour and minute as two
/// selects, each carrying the html options; a nil value takes the request's time with the `default:` hour and minute.
/// The forms it lowers are `time_select_refusal`'s.
fn emit_time_select(args: &[Expr], binding: &FormBuilderBinding, ctx: &ViewCtx) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(args.first()) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field = field_sym.as_str().to_string();
    let entries = |a: Option<&Expr>| match a.map(|a| &*a.node) {
        Some(ExprNode::Hash { entries, .. }) => entries.clone(),
        _ => Vec::new(),
    };
    let default_of = |key: &str| -> Expr {
        let value = entries(args.get(1)).iter().find_map(|(k, v)| {
            let ExprNode::Hash { entries, .. } = &*v.node else { return None };
            (matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "default"))
                .then(|| entries.iter().find_map(|(dk, dv)| {
                    matches!(&*dk.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key)
                        .then(|| crate::lower::view::time_select_default_value(dv))
                        .flatten()
                }))
                .flatten()
        });
        match value {
            Some(n) => Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: n } }),
            // Not nil: an `Integer?` parameter is an interface Go cannot convert, and -1 is no hour or minute.
            None => Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: -1 } }),
        }
    };
    let mut attrs = Vec::new();
    append_attr_parts(&mut attrs, &entries(args.get(2)));
    let attrs = if attrs.is_empty() { lit_str(String::new()) } else { string_interp(attrs) };
    // Rails' `build_hidden` merges `@html_options.slice(:disabled)`: a disabled select's date is disabled too.
    let disabled = entries(args.get(2)).iter().any(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "disabled")
            && matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: true } })
    });
    let hidden_attrs = lit_str(if disabled { " disabled=\"disabled\"".to_string() } else { String::new() });
    let name = format!("{}[{field}", binding.model_name);
    let id = field_id_value(binding, &field);
    let now = send(
        Some(send(Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Time")] })), "current", Vec::new(), None, false)),
        "strftime",
        vec![lit_str("%Y-%m-%d %H:%M:%S".to_string())],
        None,
        true,
    );
    // As its text: a nil reads "", which the helper takes as no value.
    let value = send(Some(field_value_read(binding, field_sym.clone(), ctx)), "to_s", vec![], None, false);
    // Rails joins the selects with it as written, unescaped; nil keeps the default.
    let separator = entries(args.get(1))
        .iter()
        .find_map(|(k, v)| match (&*k.node, &*v.node) {
            (ExprNode::Lit { value: Literal::Sym { value: key } }, ExprNode::Lit { value: Literal::Str { value } }) if key.as_str() == "time_separator" => {
                Some(value.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| " : ".to_string());
    let call = view_helpers_call(
        "time_select_html",
        vec![lit_str(name), id, value, now, default_of("hour"), default_of("minute"), attrs, hidden_attrs, lit_str(separator)],
    );
    vec![accumulator_append_call(call, ctx)]
}

/// `form.date_select :due, { start_year: 2020 }, { class: "x" }` as Rails' `Tags::DateSelect` renders it. A nil value shows
/// today, unless the call has a blank or a prompt to show.
fn emit_date_select(args: &[Expr], binding: &FormBuilderBinding, ctx: &ViewCtx) -> Vec<Expr> {
    let (Some(field), Ok(read)) = (field_symbol(args.first()), crate::lower::date_select::read(args.get(1), args.get(2), true, ctx.i18n.catalog())) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let name = format!("{}[{field}", binding.model_name);
    let id = field_id_value(binding, field.as_str());
    let value = send(Some(field_value_read(binding, field, ctx)), "to_s", vec![], None, false);
    let missing = if read.blank || !read.prompts.is_empty() { lit_str(String::new()) } else { today_text("current") };
    let call = date_select_call(&read, name, id, true, value, missing);
    vec![accumulator_append_call(call, ctx)]
}

fn namespaced_id(namespace: &Expr, binding: &FormBuilderBinding, field: &str) -> Expr {
    let namespace = send(Some(namespace.clone()), "to_s", vec![], None, false);
    view_helpers_call("namespaced_id", vec![namespace, lit_str(super::field_id("", &binding.model_name, field))])
}

/// A field's id as a value, under a namespace known only at render too.
fn field_id_value(binding: &FormBuilderBinding, field: &str) -> Expr {
    match &binding.id_prefix_expr {
        Some(namespace) => view_helpers_call(
            "html_escape",
            vec![namespaced_id(namespace, binding, field)],
        ),
        None => lit_str(super::field_id(&binding.id_prefix, &binding.model_name, field)),
    }
}

/// The day now by `clock`: `current` is the app's zone's, `now` the machine's.
fn today_text(clock: &str) -> Expr {
    let today = send(Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Time")] })), clock, Vec::new(), None, false);
    send(Some(today), "strftime", vec![lit_str("%Y-%m-%d".to_string())], None, true)
}

/// `select_date(@day, options, html_options)`, whose parts are `date[year]` and its like.
pub(super) fn select_date(args: &[Expr], ctx: &ViewCtx) -> Option<Expr> {
    let read = crate::lower::date_select::read(args.get(1), args.get(2), false, ctx.i18n.catalog()).ok()?;
    let value = match args.first() {
        Some(date) => send(Some(date.clone()), "to_s", vec![], None, false),
        None => today_text("current"),
    };
    Some(date_select_call(&read, read.prefix.clone(), lit_str(read.prefix.clone()), false, value, lit_str(String::new())))
}

fn date_select_call(read: &crate::lower::date_select::DateSelect, name: String, id: Expr, positional: bool, value: Expr, missing: Expr) -> Expr {
    let mut attrs = Vec::new();
    append_attr_parts(&mut attrs, &read.html);
    let attrs = if attrs.is_empty() { lit_str(String::new()) } else { string_interp(attrs) };
    let hidden_attrs = lit_str(if read.disabled { " disabled=\"disabled\"".to_string() } else { String::new() });
    let lit = |value: Literal| Expr::new(Span::synthetic(), ExprNode::Lit { value });
    let year = |given: &Option<Expr>| match given {
        None => lit(Literal::Int { value: crate::lower::date_select::NO_YEAR }),
        Some(given) if matches!(&*given.node, ExprNode::Lit { .. }) || given.ty == Some(crate::ty::Ty::Int) => given.clone(),
        // Not alone: a bound that is nil as the page renders is the default range's.
        Some(given) => Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: given.clone(), right: lit(Literal::Int { value: crate::lower::date_select::NO_YEAR }) },
        ),
    };
    view_helpers_call(
        "date_select_html",
        vec![
            lit_str(name),
            id,
            lit(Literal::Bool { value: positional }),
            lit_str(read.layout.clone()),
            value,
            missing,
            // Not the app's zone: Rails counts the years from `Date.today`.
            today_text("now"),
            year(&read.first_year),
            year(&read.last_year),
            lit_str(read.months.clone()),
            lit(Literal::Bool { value: read.two_digits }),
            lit(Literal::Bool { value: read.blank }),
            lit_str(read.prompts.clone()),
            lit_str(read.separator.clone()),
            attrs,
            hidden_attrs,
        ],
    )
}

/// `<expr>.to_s` — the coercion the escape helpers expect.
fn to_s(e: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(e),
            method: Symbol::from("to_s"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    )
}

/// `<input type="<ty>" name="..." id="..."<opts>>` — a typed input that
/// carries NO `value=` attribute, unlike [`emit_typed_input_field`].
///
/// Two field types want this, for different reasons that land on the
/// same shape: Rails never echoes a password back, and a file input
/// cannot hold a value at all (the browser rejects it — a page can't
/// pre-fill a user's filesystem path). A caller-supplied `value:` opt
/// still flows through `append_attr_parts` either way.
fn emit_valueless_input_field(
    ty: &str,
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    // Not left where the caller wrote it: `PasswordField` merges the options into `{ value: nil }`.
    let mut opts = opts.to_vec();
    if ty == "password"
        && let Some(i) = value_opt_position(&opts)
    {
        let value = opts.remove(i);
        opts.insert(0, value);
    }
    let mut out = Vec::new();
    if ty == "file" {
        const DIRECT_UPLOAD_KEY: &str = "data-direct-upload-url";
        // Rails deletes only the Symbol `:direct_upload`; a String spelling
        // stays an ordinary attribute, so find it before the keys are merged.
        let direct_upload_at = opts.iter().position(|(k, _)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "direct_upload")
        });
        // Normalize string keys to symbol keys once so every lookup
        // (`include_hidden`, `multiple`, `name`, `disabled`) and the attribute
        // renderer (`name_id_attrs_for`, `append_attr_parts`, `push_input_tail`)
        // see the exact same keys on both the hidden companion and file input.
        for (k, _) in &mut opts {
            if let ExprNode::Lit { value: Literal::Str { value } } = &*k.node {
                *k = Expr::new(
                    k.span,
                    ExprNode::Lit { value: Literal::Sym { value: Symbol::from(value.as_str()) } },
                );
            }
        }
        // Action View 8.1 consumes `include_hidden` on `file_field` (never emits it
        // as an HTML attribute). `multiple_file_field_include_hidden` defaults to
        // false in Rails 8.1, so only an explicit truthy `include_hidden:` alongside
        // truthy `multiple:` prepends the empty hidden input.
        fn is_key(k: &Expr, target: &str) -> bool {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == target)
        }
        fn last_opt<'a>(opts: &'a [(Expr, Expr)], key: &str) -> Option<&'a Expr> {
            opts.iter().rev().find(|(k, _)| is_key(k, key)).map(|(_, v)| v)
        }
        let is_lit_falsy = |e: &Expr| {
            matches!(&*e.node, ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil })
        };
        let is_lit_val = |e: &Expr| matches!(&*e.node, ExprNode::Lit { .. });
        let has_dynamic_include_hidden = opts
            .iter()
            .any(|(k, v)| is_key(k, "include_hidden") && !is_lit_val(v));
        let mult_last = last_opt(&opts, "multiple");
        let has_dynamic_mult = mult_last.is_some_and(|v| !is_lit_val(v));
        let may_emit_hidden = mult_last.is_some_and(|v| !is_lit_falsy(v))
            && last_opt(&opts, "include_hidden").is_some_and(|v| !is_lit_falsy(v));
        let has_dynamic_shared_opt = may_emit_hidden
            && (last_opt(&opts, "name").is_some_and(|v| !is_lit_val(v))
                || last_opt(&opts, "disabled").is_some_and(|v| !is_lit_val(v)));
        let direct_upload_flag = direct_upload_at.map(|i| &opts[i].1);
        let has_dynamic_direct_upload = direct_upload_flag.is_some_and(|v| !is_lit_val(v));
        // A literal truthy flag always replaces the caller's own URL.
        let replaces_url = direct_upload_flag.is_some_and(|v| is_lit_val(v) && !is_lit_falsy(v));
        let drops_dynamic_url =
            replaces_url && last_opt(&opts, DIRECT_UPLOAD_KEY).is_some_and(|v| !is_lit_val(v));
        let needs_source_order_bind = has_dynamic_include_hidden
            || has_dynamic_mult
            || has_dynamic_shared_opt
            || has_dynamic_direct_upload
            || drops_dynamic_url;
        // Evaluate non-literal option values once in source order whenever a
        // consumed (`include_hidden`, `direct_upload`), replaced
        // (`data-direct-upload-url`) or multi-consumer (`multiple`, `name`,
        // `disabled`) option would otherwise be skipped, reordered, or
        // evaluated twice.
        let mut include_hidden: Option<Expr> = None;
        let mut direct_upload: Option<Expr> = None;
        if needs_source_order_bind {
            fn rewrite_opt_expr(e: &Expr, ctx: &ViewCtx) -> Expr {
                super::predicates::rewrite_predicates_in(
                    &super::walker::rewrite_helpers_in_expr(e, ctx),
                    ctx,
                )
            }
            fn bind_opt_val(
                e: Expr,
                out: &mut Vec<Expr>,
                counter: &mut usize,
                ctx: &ViewCtx,
                preserve_array: bool,
            ) -> Expr {
                if preserve_array && let ExprNode::Array { elements, style } = &*e.node {
                    let new_elements = elements
                        .iter()
                        .map(|el| match &*el.node {
                            ExprNode::Splat { value } => Expr::new(
                                el.span,
                                ExprNode::Splat {
                                    value: bind_opt_val(value.clone(), out, counter, ctx, false),
                                },
                            ),
                            _ => bind_opt_val(el.clone(), out, counter, ctx, true),
                        })
                        .collect();
                    return Expr::new(
                        e.span,
                        ExprNode::Array { elements: new_elements, style: *style },
                    );
                }
                if let ExprNode::Hash { entries, kwargs } = &*e.node {
                    let new_entries = entries
                        .iter()
                        .map(|(k, v)| (k.clone(), bind_opt_val(v.clone(), out, counter, ctx, false)))
                        .collect();
                    return Expr::new(
                        e.span,
                        ExprNode::Hash { entries: new_entries, kwargs: *kwargs },
                    );
                }
                if matches!(&*e.node, ExprNode::Lit { .. }) {
                    return e;
                }
                let idx = *counter;
                *counter += 1;
                let tmp = Symbol::from(format!("__rh_ff_opt_{}_{idx}", e.span.start));
                out.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Var { id: VarId(0), name: tmp.clone() },
                        value: rewrite_opt_expr(&e, ctx),
                    },
                ));
                Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: tmp })
            }
            let mut counter = 0usize;
            let mut kept = Vec::with_capacity(opts.len());
            for (i, (k, v)) in opts.into_iter().enumerate() {
                if direct_upload_at == Some(i) {
                    direct_upload = Some(bind_opt_val(v, &mut out, &mut counter, ctx, false));
                } else if replaces_url && is_key(&k, DIRECT_UPLOAD_KEY) && !is_lit_val(&v) {
                    // Evaluated for its effects; the key keeps its place.
                    out.push(rewrite_opt_expr(&v, ctx));
                    kept.push((k, super::nil_lit()));
                } else if is_key(&k, "include_hidden") {
                    if may_emit_hidden {
                        include_hidden = Some(bind_opt_val(v, &mut out, &mut counter, ctx, false));
                    } else if !is_lit_val(&v) {
                        out.push(rewrite_opt_expr(&v, ctx));
                        include_hidden = Some(Expr::new(
                            Span::synthetic(),
                            ExprNode::Lit { value: Literal::Bool { value: false } },
                        ));
                    } else {
                        include_hidden = Some(v);
                    }
                } else {
                    let is_class = is_key(&k, "class");
                    let bound = bind_opt_val(v, &mut out, &mut counter, ctx, is_class);
                    kept.push((k, bound));
                }
            }
            opts = kept;
        } else {
            direct_upload = direct_upload_at.map(|i| opts.remove(i).1);
            opts.retain(|(k, v)| {
                if is_key(k, "include_hidden") {
                    include_hidden = Some(v.clone());
                    false
                } else {
                    true
                }
            });
        }
        let mult_cond: Option<Option<Expr>> = match last_opt(&opts, "multiple") {
            None => None,
            Some(v) if is_lit_falsy(v) => None,
            Some(v) if matches!(&*v.node, ExprNode::Lit { .. }) => Some(None),
            Some(v) => Some(Some(v.clone())),
        };
        if let Some(mult_dyn) = mult_cond
            && let Some(flag) = include_hidden
            && !is_lit_falsy(&flag)
        {
            let name = if let Some(given) = last_opt(&opts, "name") {
                Some(given.clone())
            } else {
                let name_id = name_id_attrs_for(binding, field_sym.as_str(), &opts);
                name_id.find(" name=\"").map(|start| {
                    let end = name_id[start + 7..].find('"').map(|i| start + 7 + i).unwrap_or(name_id.len());
                    lit_str(format!("{}[]", &name_id[start + 7..end]))
                })
            };
            if let Some(name) = name {
                let sym = |s: &str| lit_sym(Symbol::from(s));
                let mut hidden_opts: Vec<(Expr, Expr)> = last_opt(&opts, "disabled")
                    .map(|d| (sym("disabled"), d.clone()))
                    .into_iter()
                    .collect();
                hidden_opts.push((sym("name"), name));
                hidden_opts.push((sym("type"), lit_str("hidden".to_string())));
                hidden_opts.push((sym("value"), lit_str(String::new())));
                if ctx.hidden_autocomplete {
                    hidden_opts.push((sym("autocomplete"), lit_str("off".to_string())));
                }
                let mut hidden = vec![InterpPart::Text { value: "<input".to_string() }];
                append_attr_parts(&mut hidden, &hidden_opts);
                hidden.push(InterpPart::Text { value: " />".to_string() });
                let append = accumulator_append_call(string_interp(hidden), ctx);
                let flag_dyn = (!matches!(&*flag.node, ExprNode::Lit { .. })).then_some(flag);
                let guarded = match flag_dyn {
                    None => append,
                    Some(cond) => Expr::new(
                        Span::synthetic(),
                        ExprNode::If { cond, then_branch: append, else_branch: super::nil_lit() },
                    ),
                };
                out.push(match mult_dyn {
                    None => guarded,
                    Some(cond) => Expr::new(
                        Span::synthetic(),
                        ExprNode::If { cond, then_branch: guarded, else_branch: super::nil_lit() },
                    ),
                });
            }
        }
        // Rails' `convert_direct_upload_option_to_url`: `direct_upload:` is
        // no HTML attribute; a truthy one adds the URL activestorage.js reads.
        if let Some(flag) = direct_upload
            && !is_lit_falsy(&flag)
        {
            let mut url = string_interp(vec![
                InterpPart::Expr { expr: rails_protocol_expr() },
                InterpPart::Expr { expr: rails_domain_expr() },
                InterpPart::Text { value: DIRECT_UPLOAD_URL.to_string() },
            ]);
            if !matches!(&*flag.node, ExprNode::Lit { .. }) {
                let otherwise = opt_value(&opts, DIRECT_UPLOAD_KEY).unwrap_or_else(super::nil_lit);
                url = Expr::new(
                    Span::synthetic(),
                    ExprNode::If { cond: flag, then_branch: url, else_branch: otherwise },
                );
            }
            opts = assign_opt(&opts, DIRECT_UPLOAD_KEY, url);
        }
    }
    let parts = text_field_parts(ty, &opts, None, binding, field_sym.as_str());
    out.push(accumulator_append_call(string_interp(parts), ctx));
    out
}

/// `<input type="hidden" name="..." id="..."<value><opts>>` — inline
/// expansion of `form.hidden_field :field [, opts]`. The value comes from
/// an explicit `value:` opt when present (`hidden_field :referer, value:
/// @referer`), otherwise the record's attribute (resource forms) or nil
/// (non-resource) via `optional_value_attr`.
fn emit_hidden_field(
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    // `HiddenField` reverse-merges `autocomplete: "off"`, so it leads the options whoever set it.
    let mut opts = opts.to_vec();
    if ctx.hidden_autocomplete {
        let autocomplete = super::attr_parts::take_opt(&mut opts, "autocomplete").unwrap_or_else(|| lit_str("off".to_string()));
        opts.insert(0, (lit_sym(Symbol::from("autocomplete")), autocomplete));
    }
    let value = record_value_attr(binding, &field_sym, ctx);
    let parts = text_field_parts("hidden", &opts, Some(value), binding, field_sym.as_str());
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// Split `args` into positional Exprs and trailing opts entries.
/// Mirrors `classify_form_builder_args` but returns references so
/// the caller can pass them around without cloning. The trailing
/// Hash, if present, is consumed for opts; everything before it is
/// positional.
fn split_args(args: &[Expr], flatten: bool) -> (Vec<&Expr>, Vec<(Expr, Expr)>) {
    let mut positional: Vec<&Expr> = Vec::new();
    let mut opts: Vec<(Expr, Expr)> = Vec::new();
    for a in args {
        match &*a.node {
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    opts.push((k.clone(), v.clone()));
                }
            }
            ExprNode::KeywordSplat { .. } => {
                opts.push((a.clone(), super::nil_lit()));
            }
            _ if a.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 => {
                opts.push((
                    Expr::new(a.span, ExprNode::KeywordSplat { value: a.clone() }),
                    super::nil_lit(),
                ));
            }
            _ => match merged_opts(a).filter(|_| flatten) {
                Some(entries) => opts.extend(entries),
                None => positional.push(a),
            },
        }
    }
    (positional, opts)
}

/// A `merge`d branch's condition, at every depth a chained merge nests it, is a template condition, grounded as an
/// `if`'s is (`q.present?`).
fn ground_merged(v: Expr, ctx: &ViewCtx) -> Expr {
    let ExprNode::If { cond, then_branch, else_branch } = &*v.node else { return v };
    if !v.span.is_synthetic() {
        return v;
    }
    let cond = super::predicates::rewrite_predicates_in(
        &super::walker::rewrite_helpers_in_expr(cond, ctx),
        ctx,
    );
    let then_branch = ground_merged(then_branch.clone(), ctx);
    let else_branch = ground_merged(else_branch.clone(), ctx);
    Expr::new(v.span, ExprNode::If { cond, then_branch, else_branch })
}

/// `{ size: 40 }.merge(q.present? ? {} : { autofocus: "autofocus" })` (lobsters' search field) as one entry per key:
/// a key the merged Hash sets on one branch only is that branch's value or the base's (nil when neither has it, which
/// drops the attribute as Rails drops a nil option).
/// The options a field reads as more than an attribute, which a conditional merge may not set.
const CONDITIONAL_UNSAFE_KEYS: &[&str] = &[
    "name", "id", "value", "type", "size", "maxlength", "index", "namespace", "multiple", "include_blank", "prompt",
    "include_hidden", "checked", "data", "aria", "class", "skip_default_ids", "allow_method_names_outside_object",
];

fn merged_opts(e: &Expr) -> Option<Vec<(Expr, Expr)>> {
    let ExprNode::Send { recv: Some(base), method, args, block: None, .. } = &*e.node else { return None };
    if method.as_str() != "merge" || args.len() != 1 {
        return None;
    }
    let mut entries: Vec<(Expr, Expr)> = match &*base.node {
        ExprNode::Hash { entries, .. } => entries.clone(),
        _ => merged_opts(base)?,
    };
    let sym = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    };
    let hash = |h: &Expr| match &*h.node {
        ExprNode::Hash { entries, .. } => entries.iter().map(|(k, v)| Some((sym(k)?, v.clone()))).collect::<Option<Vec<_>>>(),
        _ => None,
    };
    let nil = || Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
    let set = |entries: &mut Vec<(Expr, Expr)>, key: &Symbol, value: Expr| {
        match entries.iter_mut().find(|(k, _)| sym(k).as_ref() == Some(key)) {
            Some(entry) => entry.1 = value,
            None => entries.push((lit_sym(key.clone()), value)),
        }
    };
    let arg = &args[0];
    if let Some(merged) = hash(arg) {
        for (k, v) in merged {
            set(&mut entries, &k, v);
        }
        return Some(entries);
    }
    let ExprNode::If { cond, then_branch, else_branch } = &*arg.node else { return None };
    let (then_hash, else_hash) = (hash(then_branch)?, hash(else_branch)?);
    let mut keys: Vec<Symbol> = Vec::new();
    for (k, _) in then_hash.iter().chain(else_hash.iter()) {
        if !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    // Not a key the field reads as more than an attribute (a `name:` override, `size:` → cols/rows): absent and nil
    // differ there, and a branch value cannot say which.
    if keys.iter().any(|k| CONDITIONAL_UNSAFE_KEYS.contains(&k.as_str())) {
        return None;
    }
    for key in keys {
        let base_value = entries.iter().find(|(k, _)| sym(k).as_ref() == Some(&key)).map(|(_, v)| v.clone());
        let side = |h: &[(Symbol, Expr)]| h.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()).or_else(|| base_value.clone()).unwrap_or_else(nil);
        let value = Expr::new(
            Span::synthetic(),
            ExprNode::If { cond: cond.clone(), then_branch: side(&then_hash), else_branch: side(&else_hash) },
        );
        set(&mut entries, &key, value);
    }
    Some(entries)
}

/// The ` name="..." id="..."` fragment for a form field. A resource form
/// nests the field under the model prefix (`user[email]` / `user_email`);
/// a non-resource form (`form_with url:` — empty `model_name`) names the
/// field bare (`email` / `email`), matching Rails' non-model form output.
fn name_id_attrs(binding: &FormBuilderBinding, field: &str) -> String {
    let id = super::field_id(&binding.id_prefix, &binding.model_name, field);
    if binding.model_name.is_empty() {
        format!(" name=\"{field}\" id=\"{id}\"")
    } else {
        format!(" name=\"{}[{field}]\" id=\"{id}\"", binding.model_name)
    }
}

/// Same, minus any attribute the call site set explicitly. Rails' field
/// helpers OVERRIDE the generated `name`/`id` from the options rather
/// than emitting both — `options.fetch("name") { tag_name(...) }`.
/// lobsters' settings form does exactly this
/// (`f.password_field :current_password, name: "current_password"`,
/// so the controller reads it outside `user[...]`), and emitting both
/// produced a duplicate `name=` attribute — the browser keeps the
/// FIRST, so the field posted under the wrong key.
fn name_id_attrs_for(binding: &FormBuilderBinding, field: &str, opts: &[(Expr, Expr)]) -> String {
    let has = |key: &str| {
        opts.iter().any(|(k, _)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                if value.as_str() == key)
        })
    };
    let full = name_id_attrs(binding, field);
    if !has("name") && !has("id") {
        return full;
    }
    // Rebuild keeping only the halves the call site did NOT set.
    let id = super::field_id(&binding.id_prefix, &binding.model_name, field);
    let name = if binding.model_name.is_empty() {
        field.to_string()
    } else {
        format!("{}[{field}]", binding.model_name)
    };
    let mut out = String::new();
    if !has("name") {
        out.push_str(&format!(" name=\"{name}\""));
    }
    if !has("id") {
        out.push_str(&format!(" id=\"{id}\""));
    }
    out
}

/// The ` for="..."` fragment of a `<label>`, prefixed for resource forms and
/// bare for non-resource forms (see `name_id_attrs`).
fn label_for_attr(binding: &FormBuilderBinding, field: &str) -> String {
    format!(
        " for=\"{}\"",
        super::field_id(&binding.id_prefix, &binding.model_name, field)
    )
}

fn push_id_prefix_open(
    parts: &mut Vec<InterpPart>,
    attr_name: &str,
    binding: &FormBuilderBinding,
    field: &str,
) {
    if let Some(ns_expr) = &binding.id_prefix_expr {
        parts.push(InterpPart::Text { value: format!(" {attr_name}=\"") });
        parts.push(InterpPart::Expr {
            expr: view_helpers_call(
                "html_escape",
                vec![namespaced_id(ns_expr, binding, field)],
            ),
        });
    } else {
        parts.push(InterpPart::Text {
            value: format!(" {attr_name}=\"{}", super::field_id(&binding.id_prefix, &binding.model_name, field)),
        });
    }
}

fn push_label_for_parts(
    parts: &mut Vec<InterpPart>,
    binding: &FormBuilderBinding,
    field: &str,
    of_value: Option<&Expr>,
) {
    push_id_prefix_open(parts, "for", binding, field);
    if let Some(value) = of_value
        && !matches!(&*value.node, ExprNode::Lit { value: Literal::Nil })
    {
        parts.push(InterpPart::Text { value: "_".to_string() });
        parts.push(id_value_part(value));
    }
    parts.push(InterpPart::Text { value: "\"".to_string() });
}

fn push_name_id_parts(
    parts: &mut Vec<InterpPart>,
    binding: &FormBuilderBinding,
    name_id: &str,
    field: &str,
) {
    if binding.id_prefix_expr.is_some()
        && let Some(id_pos) = name_id.find(" id=\"")
    {
        let after_open = id_pos + 5;
        let id_end = name_id[after_open..].find('"').map(|i| after_open + i + 1).unwrap_or(name_id.len());
        if id_pos > 0 {
            parts.push(InterpPart::Text { value: name_id[..id_pos].to_string() });
        }
        push_id_prefix_open(parts, "id", binding, field);
        parts.push(InterpPart::Text { value: format!("\"{}", &name_id[id_end..]) });
    } else if !name_id.is_empty() {
        parts.push(InterpPart::Text { value: name_id.to_string() });
    }
}

/// The ` value="…"` part of a field the record fills. Rails writes `value=""` for a `""` and nothing for nil; a column
/// whose `""` may stand for a new record's nil (`kept_empty_column_names`) writes neither, as before.
fn record_value_attr(binding: &FormBuilderBinding, field: &Symbol, ctx: &ViewCtx) -> Expr {
    let kept = binding.metadata_class(ctx).and_then(|class| ctx.kept_empty_columns.get(class)).is_some_and(|s| s.contains(field.as_str()))
        || binding.metadata_class(ctx).and_then(|class| ctx.store_readers.get(class)).is_some_and(|s| s.contains(field.as_str()));
    let helper = if kept && !binding.valueless() { "value_attr" } else { "optional_value_attr" };
    view_helpers_call(helper, vec![field_value_read(binding, field.clone(), ctx)])
}

/// The value expression a field reads: the record's attribute for a
/// resource form, or `nil` for a non-resource form (no record to read —
/// `optional_value_attr(nil)` then omits the `value=` attr, matching Rails
/// rendering an empty non-model field).
fn field_value_read(binding: &FormBuilderBinding, field: Symbol, ctx: &ViewCtx) -> Expr {
    if binding.valueless() {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
    } else {
        record_field_read(binding, field, ctx)
    }
}

/// True when `opts` carries an explicit `value:` — a `hidden_field` with a
/// caller-supplied value uses it instead of reading the record attribute.
fn opts_have_key(opts: &[(Expr, Expr)], key: &str) -> bool {
    opts.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key))
}

fn opts_have_value(opts: &[(Expr, Expr)]) -> bool {
    opts.iter().any(|(k, _)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "value")
    })
}

/// `<label for="<model_name>_<field>"<opts>><CapField></label>` —
/// inline expansion of `form.label :field [, opts]`. The field name
/// is statically known (a Symbol literal); the capitalized form
/// (Rails' default label text) likewise lowers to a literal at this
/// point. Opts produce additional `name="<escaped_value>"` attrs in
/// source order, matching Rails' `render_attrs` iteration of the
/// merged `{ for: … }.merge(opts)` hash.
fn emit_label(
    field: Option<&Expr>,
    text: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    // A nil text is none.
    let text = text.filter(|text| !matches!(&*text.node, ExprNode::Lit { value: Literal::Nil }));
    let mut parts = vec![InterpPart::Text { value: "<label".to_string() }];
    // `value:` names the radio button or check box of that value, and is no attribute of the label's.
    let of_value = opt_value(opts, "value");
    let own: Vec<(Expr, Expr)> = opts
        .iter()
        .filter(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "value"))
        .cloned()
        .collect();
    append_attr_parts(&mut parts, &own);
    if !opts_have_key(opts, "for") {
        push_label_for_parts(&mut parts, binding, field_sym.as_str(), of_value.as_ref());
    }
    parts.push(InterpPart::Text { value: ">".to_string() });
    // Explicit text positional (`f.label :username, "Username:"`) wins
    // over the humanized field name; a literal folds into the text run,
    // anything else escapes at runtime.
    match text {
        Some(t) => match &*t.node {
            ExprNode::Lit { value: Literal::Str { value } } => {
                parts.push(InterpPart::Text { value: value.clone() });
            }
            _ => parts.push(InterpPart::Expr {
                expr: view_helpers_call("html_escape", vec![to_s(t.clone())]),
            }),
        },
        None if opt_value(opts, "value").and_then(|v| literal_text(&v)).is_some() => {
            // Rails reads the text of `status.draft`: a translation, else the value for a model and the field for none.
            let value = opt_value(opts, "value").and_then(|v| literal_text(&v)).unwrap_or_default();
            let field = field_sym.as_str();
            let named = format!("{field}.{value}");
            let text = match binding.metadata_class(ctx) {
                Some(class) => {
                    let text = ctx.i18n.label_for(class, &translated_name(&binding.model_name), &named);
                    if text == crate::i18n::humanize(&named.replace('.', "_")) { crate::i18n::humanize(value.rsplit('.').next().unwrap_or(&value)) } else { text }
                }
                None => {
                    let text = ctx.i18n.label(&translated_name(&binding.model_name), &named);
                    if text == crate::i18n::humanize(&named) { ctx.i18n.label(&translated_name(&binding.model_name), field) } else { text }
                }
            };
            parts.push(InterpPart::Text { value: html_escape_static(&text) });
        }
        None => parts.push(InterpPart::Text {
            value: html_escape_static(&binding.metadata_class(ctx).map(|class| ctx.i18n.label_for(class, &translated_name(&binding.model_name), field_sym.as_str())).unwrap_or_else(|| ctx.i18n.label(&translated_name(&binding.model_name), field_sym.as_str()))),
        }),
    }
    parts.push(InterpPart::Text { value: "</label>".to_string() });
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// Runtime-resolved input / textarea for `form.text_field :field, **helper(...)`
/// (and sibling single-field inputs whose options include a splatted or computed Hash).
fn emit_dynamic_input_field(
    kind: FormBuilderMethod,
    field: Option<&Expr>,
    opt_args: &[Expr],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field_name = field_sym.as_str();
    let default_name = if binding.model_name.is_empty() {
        field_name.to_string()
    } else {
        format!("{}[{field_name}]", binding.model_name)
    };
    let default_id = super::field_id(&binding.id_prefix, &binding.model_name, field_name);

    let mut merged: Option<Expr> = None;
    if matches!(kind, FormBuilderMethod::HiddenField) && ctx.hidden_autocomplete {
        merged = Some(Expr::new(
            Span::synthetic(),
            ExprNode::Hash {
                entries: vec![(lit_sym(Symbol::from("autocomplete")), lit_str("off".to_string()))],
                kwargs: false,
            },
        ));
    }
    for arg in opt_args {
        let mut expr = match &*arg.node {
            ExprNode::KeywordSplat { value } => value.clone(),
            _ => arg.clone(),
        };
        expr = super::walker::rewrite_helpers_in_expr(&expr, ctx);
        if let ExprNode::Hash { entries, kwargs } = &mut *expr.node {
            *kwargs = false;
            for (_, v) in entries.iter_mut() {
                *v = ground_merged(v.clone(), ctx);
            }
        }
        merged = Some(match merged {
            None => expr,
            Some(prev) => Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(prev),
                    method: Symbol::from("merge"),
                    args: vec![expr],
                    block: None,
                    parenthesized: true,
                },
            ),
        });
    }
    let opts_expr = merged.unwrap_or_else(|| {
        Expr::new(Span::synthetic(), ExprNode::Hash { entries: vec![], kwargs: false })
    });

    if matches!(kind, FormBuilderMethod::TextArea) {
        let body = view_helpers_call("escape_or_empty", vec![field_value_read(binding, field_sym, ctx)]);
        let call = view_helpers_call(
            "form_text_area_tag",
            vec![lit_str(default_name), lit_str(default_id), body, opts_expr],
        );
        return vec![accumulator_append_call(call, ctx)];
    }

    let (ty, value_attr) = match kind {
        FormBuilderMethod::TextField => ("text", record_value_attr(binding, &field_sym, ctx)),
        FormBuilderMethod::HiddenField => ("hidden", record_value_attr(binding, &field_sym, ctx)),
        FormBuilderMethod::PasswordField => ("password", lit_str(String::new())),
        FormBuilderMethod::EmailField => ("email", record_value_attr(binding, &field_sym, ctx)),
        FormBuilderMethod::UrlField => ("url", record_value_attr(binding, &field_sym, ctx)),
        FormBuilderMethod::NumberField => ("number", record_value_attr(binding, &field_sym, ctx)),
        FormBuilderMethod::RangeField => ("range", record_value_attr(binding, &field_sym, ctx)),
        FormBuilderMethod::SearchField => ("search", record_value_attr(binding, &field_sym, ctx)),
        FormBuilderMethod::TelephoneField => ("tel", record_value_attr(binding, &field_sym, ctx)),
        _ => ("text", record_value_attr(binding, &field_sym, ctx)),
    };
    let call = view_helpers_call(
        "form_input_tag",
        vec![lit_str(ty.to_string()), lit_str(default_name), lit_str(default_id), value_attr, opts_expr],
    );
    vec![accumulator_append_call(call, ctx)]
}

/// `<input type="text" name="<model_name>[<field>]" id="<model_name>_<field>"<value_attr><opts>>`
/// — inline expansion of `form.text_field :field [, opts]`. The
/// `value` attribute is emitted via `ViewHelpers.optional_value_attr`
/// so it's omitted when the record's attribute is nil-or-empty
/// (matches Rails' runtime behavior; centralized in one runtime
/// helper rather than reconstructed per call site).
fn emit_text_field(
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let value = record_value_attr(binding, &field_sym, ctx);
    let parts = text_field_parts("text", opts, Some(value), binding, field_sym.as_str());
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// `<input<opts>[ size] type="<ty>"<value> name="…" id="…" />` — Rails'
/// `Tags::TextField#render`: the caller's options first, `size` taken
/// from `maxlength:` when not given, `type` and the value unless the
/// caller set them, then the name and id it did not, closed by `tag`'s
/// ` />`. `value` is the computed ` value="…"` part, if the field has one.
fn text_field_parts(
    ty: &str,
    opts: &[(Expr, Expr)],
    value: Option<Expr>,
    binding: &FormBuilderBinding,
    field: &str,
) -> Vec<InterpPart> {
    let opts = &default_type_opt(opts, ty);
    let mut parts = vec![InterpPart::Text { value: "<input".to_string() }];
    append_attr_parts(&mut parts, opts);
    if !opts_have_key(opts, "size")
        && let Some(max) = opt_value(opts, "maxlength")
    {
        super::attr_parts::push_escaped_attr(&mut parts, "size", &max);
    }
    push_input_tail(&mut parts, ty, value.filter(|_| !opts_have_value(opts)), binding, field, opts);
    parts
}

/// ` type="<ty>"`, then `value`, then the name and id, then ` />`: what
/// every `TextField` subclass appends after its options.
fn push_input_tail(
    parts: &mut Vec<InterpPart>,
    ty: &str,
    value: Option<Expr>,
    binding: &FormBuilderBinding,
    field: &str,
    opts: &[(Expr, Expr)],
) {
    if !opts_have_key(opts, "type") {
        parts.push(InterpPart::Text { value: format!(" type=\"{ty}\"") });
    }
    if let Some(value) = value {
        parts.push(InterpPart::Expr { expr: value });
    }
    let name_id = name_id_attrs_for(binding, field, opts);
    let has_explicit_name = opts.iter().any(|(k, _)| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str() == "name",
        ExprNode::Lit { value: Literal::Str { value } } => value.as_str() == "name",
        _ => false,
    });
    let mult_val = (ty == "file" && !has_explicit_name).then(|| {
        opts.iter().rev().find_map(|(k, v)| {
            let is_mult = match &*k.node {
                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str() == "multiple",
                ExprNode::Lit { value: Literal::Str { value } } => value.as_str() == "multiple",
                _ => false,
            };
            is_mult.then(|| v.clone())
        })
    }).flatten();
    if let Some(mv) = mult_val
        && !matches!(&*mv.node, ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil })
        && let Some(start) = name_id.find(" name=\"")
    {
        let end = name_id[start + 7..].find('"').map(|i| start + 7 + i).unwrap_or(name_id.len());
        let base_name = &name_id[start + 7..end];
        if matches!(&*mv.node, ExprNode::Lit { .. }) {
            let updated = format!("{} name=\"{base_name}[]\"{}", &name_id[..start], &name_id[end + 1..]);
            push_name_id_parts(parts, binding, &updated, field);
            parts.push(InterpPart::Text { value: " />".to_string() });
        } else {
            parts.push(InterpPart::Text {
                value: format!("{} name=\"{base_name}", &name_id[..start]),
            });
            parts.push(InterpPart::Expr {
                expr: Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: mv,
                        then_branch: lit_str("[]".to_string()),
                        else_branch: lit_str(String::new()),
                    },
                ),
            });
            parts.push(InterpPart::Text { value: "\"".to_string() });
            push_name_id_parts(parts, binding, &name_id[end + 1..], field);
            parts.push(InterpPart::Text { value: " />".to_string() });
        }
    } else {
        push_name_id_parts(parts, binding, &name_id, field);
        parts.push(InterpPart::Text { value: " />".to_string() });
    }
}

/// The options with `key` set to `value` where the caller's stood, or after
/// them: a Hash keeps an assigned key where it was (`options["type"] = "checkbox"`).
fn assign_opt(opts: &[(Expr, Expr)], key: &str, value: Expr) -> Vec<(Expr, Expr)> {
    let mut out = opts.to_vec();
    match out.iter().position(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key)) {
        Some(i) => out[i].1 = value,
        None => out.push((lit_sym(Symbol::from(key)), value)),
    }
    out
}

/// `options["type"] ||= field_type`: a caller's `type:` that is nil or false,
/// at render or as a literal, is the field's own type, in its place.
fn default_type_opt(opts: &[(Expr, Expr)], ty: &str) -> Vec<(Expr, Expr)> {
    let Some(given) = opt_value(opts, "type") else {
        return opts.to_vec();
    };
    let typed = match &*given.node {
        ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } } => given,
        ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } } => lit_str(ty.to_string()),
        _ => Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left: given,
                right: lit_str(ty.to_string()),
            },
        ),
    };
    assign_opt(opts, "type", typed)
}

fn opt_value(opts: &[(Expr, Expr)], key: &str) -> Option<Expr> {
    opts.iter().find_map(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key).then(|| v.clone())
    })
}

/// A textarea has no `size` attribute. Rails splits `size: "100x5"`
/// into `cols="100" rows="5"` and drops the `size` key (a bare
/// `size: 100` sets cols only). lobsters' settings page writes
/// `f.text_area :about, size: "100x5"`, which reached the page as a
/// literal `size="100x5"` — an attribute no browser acts on, so the
/// About box rendered at its default dimensions.
fn expand_textarea_size(opts: &mut Vec<(Expr, Expr)>) {
    let Some(size) = super::attr_parts::take_opt(opts, "size") else {
        return;
    };
    let Some(spec) = str_or_sym_lit(&size) else {
        // A computed size can't be split at compile time. Rails would,
        // at request time; putting the un-split value back keeps the
        // old behavior rather than dropping the author's intent.
        opts.push((lit_sym(Symbol::from("size")), size));
        return;
    };
    let (cols, rows) = match spec.split_once('x') {
        Some((c, r)) => (c.to_string(), Some(r.to_string())),
        None => (spec, None),
    };
    opts.push((lit_sym(Symbol::from("cols")), lit_str(cols)));
    if let Some(rows) = rows {
        opts.push((lit_sym(Symbol::from("rows")), lit_str(rows)));
    }
}

/// `<textarea name="<model_name>[<field>]" id="<model_name>_<field>"<opts>><escaped_body></textarea>`
/// — inline expansion of `form.text_area :field [, opts]`. The body
/// content runs through `ViewHelpers.escape_or_empty(record.field)`
/// so nil values render as an empty textarea body (matches Rails'
/// runtime). The form alias `textarea` was already normalized to
/// `text_area` by `classify_form_builder_method`.
fn emit_text_area(
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field_str = field_sym.as_str();
    // A textarea has no `value` ATTRIBUTE — Rails deletes `value:` from
    // the options and renders it as the element's body instead, so an
    // explicit `value:` overrides the record read. lobsters' comment box
    // relies on this (`f.text_area "comment", value: comment.comment`);
    // rendered as an attribute it produced an empty box carrying a
    // stray `value=""`.
    let mut opts = opts.to_vec();
    let body_value = super::attr_parts::take_opt(&mut opts, "value")
        .unwrap_or_else(|| field_value_read(binding, field_sym.clone(), ctx));
    // Not split in place: Rails assigns `cols` / `rows` after `add_default_name_and_field`.
    let mut sized = super::attr_parts::take_opt(&mut opts, "size").map(|size| vec![(lit_sym(Symbol::from("size")), size)]).unwrap_or_default();
    expand_textarea_size(&mut sized);
    let mut parts = vec![InterpPart::Text { value: "<textarea".to_string() }];
    append_attr_parts(&mut parts, &opts);
    let name_id = name_id_attrs_for(binding, field_str, &opts);
    push_name_id_parts(&mut parts, binding, &name_id, field_str);
    append_attr_parts(&mut parts, &sized);
    // Rails opens a textarea's content with a newline (the HTML spec
    // lets a parser swallow one, so it protects a body that itself
    // starts with one).
    parts.push(InterpPart::Text {
        value: ">\n".to_string(),
    });
    parts.push(InterpPart::Expr {
        expr: view_helpers_call("escape_or_empty", vec![body_value]),
    });
    parts.push(InterpPart::Text {
        value: "</textarea>".to_string(),
    });
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// The custom element the rich-text editor instantiates on, and the
/// default class Rails gives it.
///
/// ONE PLACE, on purpose. Action Text's server side is editor-neutral
/// — the same `has_rich_text`, the same `ActionText::RichText` row,
/// the same canonical `<action-text-attachment>` markup — and the only
/// thing that changes between front ends is this pair. Trix is what
/// Rails ships and what the corpus runs; Lexxy (the Basecamp editor
/// that supersedes it) is `("lexxy-editor", "lexxy-content")` plus its
/// own two data attributes, and nothing else in this file would move.
///
/// It is a constant rather than a setting because nothing yet reads
/// the app's bundle: roundhouse does not ingest the Gemfile, so there
/// is no evidence to switch on. When it does, this is the switch.
const EDITOR_TAG: &str = "trix-editor";
const EDITOR_DEFAULT_CLASS: &str = "trix-content";

/// Active Storage's conventional mount points, which Trix reads to
/// upload a dropped file and to build a blob URL.
///
/// LITERAL PATHS, and stated as such: Rails fills these from
/// `rails_direct_uploads_url` / `rails_service_blob_url`, route
/// helpers the Active Storage engine installs. Active Storage is not
/// modeled, so the routes do not exist here and neither does anything
/// that could serve an upload. Emitting the conventional locations
/// keeps the markup Rails-shaped for the editor's own initialization
/// (Trix reads both attributes at connect time) and costs nothing;
/// what it does NOT do is make attachments work. Both Rails helpers
/// are `_url` (absolute) forms, so the emission prefixes
/// `#{Rails.application.request_url_protocol}#{Rails.application.request_url_host}` — the
/// same grounding every bare `_url` helper gets (`absolute_url_interp`).
const DIRECT_UPLOAD_URL: &str = "/rails/active_storage/direct_uploads";
const BLOB_URL_TEMPLATE: &str =
    "/rails/active_storage/blobs/redirect/:signed_id/:filename";

/// `form.rich_text_area :body [, opts]` — Rails' `rich_textarea_tag`,
/// inline.
///
/// Two elements, in Rails' order:
///
/// ```html
/// <input type="hidden" name="message[body]" id="message_body_trix_input" value="…" autocomplete="off">
/// <trix-editor id="message_body" input="message_body_trix_input" class="trix-content" data-…></trix-editor>
/// ```
///
/// The hidden input is the one that submits: Trix writes the editor's
/// markup into it on every change, so `message[body]` arrives as HTML
/// and lands on the `body=` writer `has_rich_text` synthesized. The
/// editor element carries the id pairing (`input=`) that binds them.
///
/// The input's id is Rails' spelling: `dom_id(record,
/// "<field_id>_trix_input")` — `message_body_trix_input_message` for a
/// new record, `…_message_<key>` for a saved one — resolved by the
/// runtime `dom_id` at render time, because persistence is a runtime
/// question. (Rails needs the record suffix because two forms for
/// DIFFERENT records can share a page.) Only a builder with no record
/// (`model_name` empty) keeps the bare `<field_id>_trix_input`; Rails
/// there falls back to a process-global counter no emit could match
/// anyway.
///
/// `class:` REPLACES `trix-content` rather than adding to it, which
/// is Rails' own `options[:class] ||=` semantics — campfire passes
/// `class: "input"` and gets exactly that.
///
/// The `value` attribute rides `optional_value_attr`, so an empty
/// markup read drops the attribute the way Rails' nil-valued
/// `hidden_field_tag` does. (The synthesized rich-text reader answers
/// `""` where Rails answers nil for a record with no rich-text row —
/// one conditional covers both spellings. A PERSISTED row whose
/// markup is genuinely empty would render `value=""` on Rails and
/// nothing here; no fixture writes one.)
fn emit_rich_text_area(
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    block: Option<(&[Symbol], &Expr)>,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    if ctx.lexxy {
        return emit_lexxy_editor(field, opts, binding, block, ctx);
    }
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field_str = field_sym.as_str();
    let editor_id = super::field_id(&binding.id_prefix, &binding.model_name, field_str);
    let name = if binding.model_name.is_empty() {
        field_str.to_string()
    } else {
        format!("{}[{field_str}]", binding.model_name)
    };
    // Rails: `dom_id(record, "<field_id>_trix_input")` — a runtime
    // resolution because the record's persistence decides the suffix.
    // Emitted TWICE (the input's `id`, the editor's `input=` pairing);
    // `dom_id` is a pure read, so the second call answers the same.
    let input_id_part = || -> InterpPart {
        if binding.model_name.is_empty() {
            InterpPart::Text { value: format!("{editor_id}_trix_input") }
        } else {
            let record = Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: VarId(0), name: binding.record_var.clone() },
            );
            // A Symbol suffix, matching `dom_id`'s declared contract
            // (`?Symbol? suffix`) and Rails' own call spelling.
            let suffix = Expr::new(
                Span::synthetic(),
                ExprNode::Lit {
                    value: Literal::Sym {
                        value: Symbol::from(format!("{editor_id}_trix_input").as_str()),
                    },
                },
            );
            InterpPart::Expr {
                expr: view_helpers_call("dom_id", vec![record, suffix]),
            }
        }
    };

    let mut opts = opts.to_vec();
    // Rails deletes `value:` from the editor's options and routes it to
    // the hidden input; without an explicit one the value is the
    // record's own markup.
    let value = super::attr_parts::take_opt(&mut opts, "value").unwrap_or_else(|| {
        rich_text_markup_read(binding, field_sym.clone())
    });

    let mut parts: Vec<InterpPart> = Vec::new();
    parts.push(InterpPart::Text {
        value: format!("<input type=\"hidden\"{} name=\"{name}\" id=\"", if ctx.hidden_autocomplete { " autocomplete=\"off\"" } else { "" }),
    });
    parts.push(input_id_part());
    parts.push(InterpPart::Text { value: "\"".to_string() });
    parts.push(InterpPart::Expr {
        expr: view_helpers_call("optional_value_attr", vec![value]),
    });
    parts.push(InterpPart::Text {
        value: format!("><{EDITOR_TAG} id=\"{editor_id}\" input=\""),
    });
    parts.push(input_id_part());
    parts.push(InterpPart::Text { value: "\"".to_string() });
    // `class:` from the call site wins; otherwise Rails' default. Taken
    // out of `opts` either way so `append_attr_parts` cannot emit a
    // second `class=`.
    match super::attr_parts::take_opt(&mut opts, "class") {
        Some(cls) => {
            parts.push(InterpPart::Text { value: " class=\"".to_string() });
            parts.push(InterpPart::Expr {
                expr: view_helpers_call("html_escape", vec![simplify_class_array(&cls)]),
            });
            parts.push(InterpPart::Text { value: "\"".to_string() });
        }
        None => parts.push(InterpPart::Text {
            value: format!(" class=\"{EDITOR_DEFAULT_CLASS}\""),
        }),
    }
    // Rails fills both from `_url` (absolute) helpers, so each takes
    // the request-host grounding every bare `_url` helper gets.
    parts.push(InterpPart::Text { value: " data-direct-upload-url=\"".to_string() });
    parts.push(InterpPart::Expr { expr: rails_protocol_expr() });
    parts.push(InterpPart::Expr { expr: rails_domain_expr() });
    parts.push(InterpPart::Text {
        value: format!("{DIRECT_UPLOAD_URL}\" data-blob-url-template=\""),
    });
    parts.push(InterpPart::Expr { expr: rails_protocol_expr() });
    parts.push(InterpPart::Expr { expr: rails_domain_expr() });
    parts.push(InterpPart::Text {
        value: format!("{BLOB_URL_TEMPLATE}\""),
    });
    append_attr_parts(&mut parts, &opts);
    parts.push(InterpPart::Text {
        value: format!("></{EDITOR_TAG}>"),
    });
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// `form.rich_text_area :body [, opts] [do … end]` under the `lexxy`
/// gem, which swaps Action Text's helper for its own
/// (`lexxy/rich_text_area_tag.rb`, `action_text_tag.rb` — the path Rails
/// without `ActionText::Editor` takes, campfire's). One element, no
/// hidden input:
///
/// ```html
/// <lexxy-editor <opts, the upload URLs inside data:> id="message_body"
///   input="message_body_trix_input_message" name="message[body]"
///   [value="…"] [class="lexxy-content"]>…the block…</lexxy-editor>
/// ```
///
/// The ORDER is the gem's, traced from its option hash: the call's
/// options as written (the two upload URLs appended into its `data:`),
/// then `id` and `input` (`add_default_name_and_id`, the Trix-era input
/// name kept — absent under Rails' `ActionText::Editor` adapter, see
/// `lexxy_uses_editor_adapter`), then `name`, then `value`, `class` and `data` only when
/// the call did not give them — each a `||=` onto the hash. Measured
/// against campfire's room page under Rails.
///
/// `value` is the record's rich text through
/// `ActionText.lexxy_editor_value` (the gem's
/// `render_custom_attachments_in`), omitted when blank — a new
/// message's composer carries none. An explicit `value:` String passes
/// through; anything else is taken to be rich text, as the gem does
/// with whatever answers `body`.
fn emit_lexxy_editor(
    field: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    block: Option<(&[Symbol], &Expr)>,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let Some(field_sym) = field_symbol(field) else {
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    };
    let field_str = field_sym.as_str();
    let editor_id = super::field_id(&binding.id_prefix, &binding.model_name, field_str);
    let name = if binding.model_name.is_empty() {
        field_str.to_string()
    } else {
        format!("{}[{field_str}]", binding.model_name)
    };

    let mut opts = opts.to_vec();
    let rich_text_value = |rich_text: Expr| {
        let html = send(Some(rich_text), "body_before_type_cast", Vec::new(), None, false);
        send(
            Some(Expr::new(
                Span::synthetic(),
                ExprNode::Const { path: vec![Symbol::from("ActionText")] },
            )),
            "lexxy_editor_value",
            vec![html],
            None,
            true,
        )
    };
    let is_rich_text_expr = |e: &Expr| -> bool {
        match e.ty.as_ref() {
            Some(crate::ty::Ty::Class { id, .. }) => id.0.as_str() == "ActionText::RichText",
            Some(crate::ty::Ty::Union { variants }) => variants.iter().any(|v| {
                matches!(v, crate::ty::Ty::Class { id, .. } if id.0.as_str() == "ActionText::RichText")
            }),
            _ => false,
        }
    };
    let value = match super::attr_parts::take_opt(&mut opts, "value") {
        Some(v) if matches!(v.ty, Some(crate::ty::Ty::Str)) => Some(v),
        Some(v) if is_rich_text_expr(&v) => Some(rich_text_value(v)),
        // Untyped or nilable explicit `value:` (e.g. `value: board&.card_template_html`
        // in a template): do not assume it answers `body_before_type_cast`, which raises
        // on `nil` or a plain String. Passing `v.to_s` through `lexxy_editor_value`
        // handles RichText (`to_s` renders its HTML), String, and `nil` (empty -> omitted).
        Some(v) => Some(send(
            Some(Expr::new(
                Span::synthetic(),
                ExprNode::Const { path: vec![Symbol::from("ActionText")] },
            )),
            "lexxy_editor_value",
            vec![send(Some(v), "to_s", Vec::new(), None, false)],
            None,
            true,
        )),
        None if binding.model_name.is_empty() => None,
        None => {
            let record_ref = Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: VarId(0), name: binding.record_var.clone() },
            );
            Some(rich_text_value(send(Some(record_ref), field_str, Vec::new(), None, false)))
        }
    };

    // The two upload URLs ride in `data:` — the call's own hash when it
    // wrote one, where they render after its entries.
    let upload_url = |path: &str| {
        string_interp(vec![
            InterpPart::Expr { expr: rails_protocol_expr() },
            InterpPart::Expr { expr: rails_domain_expr() },
            InterpPart::Text { value: path.to_string() },
        ])
    };
    let sym = |s: &str| {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: Symbol::from(s) } })
    };
    let url_entries = vec![
        (sym("direct_upload_url"), upload_url(DIRECT_UPLOAD_URL)),
        (sym("blob_url_template"), upload_url(BLOB_URL_TEMPLATE)),
    ];
    let has_class = opts.iter().any(|(k, _)| is_sym(k, "class"));
    let mut data_in_opts = false;
    for (k, v) in opts.iter_mut() {
        if is_sym(k, "data") {
            if let ExprNode::Hash { entries, .. } = &mut *v.node {
                entries.extend(url_entries.iter().cloned());
                data_in_opts = true;
            }
        }
    }

    let input_id = match binding.model_name.is_empty() {
        true => InterpPart::Text { value: format!("{editor_id}_trix_input") },
        false => {
            let record = Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: VarId(0), name: binding.record_var.clone() },
            );
            InterpPart::Expr {
                expr: view_helpers_call(
                    "dom_id",
                    vec![record, sym(&format!("{editor_id}_trix_input"))],
                ),
            }
        }
    };

    let mut parts: Vec<InterpPart> = vec![InterpPart::Text { value: "<lexxy-editor".to_string() }];
    append_attr_parts(&mut parts, &opts);
    // The Editor adapter (`ctx.lexxy_editor_adapter`) writes no `input`.
    if ctx.lexxy_editor_adapter {
        parts.push(InterpPart::Text { value: format!(" id=\"{editor_id}\" name=\"{name}\"") });
    } else {
        parts.push(InterpPart::Text { value: format!(" id=\"{editor_id}\" input=\"") });
        parts.push(input_id);
        parts.push(InterpPart::Text { value: format!("\" name=\"{name}\"") });
    }
    if let Some(value) = value {
        parts.push(InterpPart::Expr { expr: view_helpers_call("optional_value_attr", vec![value]) });
    }
    if !has_class {
        parts.push(InterpPart::Text { value: " class=\"lexxy-content\"".to_string() });
    }
    if !data_in_opts {
        let data = Expr::new(
            Span::synthetic(),
            ExprNode::Hash { entries: url_entries, kwargs: false },
        );
        append_attr_parts(&mut parts, &[(sym("data"), data)]);
    }
    parts.push(InterpPart::Text { value: ">".to_string() });

    let mut out = vec![accumulator_append_call(string_interp(parts), ctx)];
    if let Some((params, body)) = block {
        let inner = ctx.with_locals(params.iter().map(|p| p.as_str().to_string()));
        out.extend(walk_body(body, &inner));
    }
    out.push(accumulator_append_call(lit_str("</lexxy-editor>".to_string()), ctx));
    out
}

fn is_sym(e: &Expr, name: &str) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name)
}

/// `Rails.application.request_url_host` as an Expr — the host half of the
/// absolute-URL grounding (`absolute_url_interp`'s), rebuilt here for
/// attribute values whose PATH is a literal rather than a route helper.
fn rails_domain_expr() -> Expr {
    super::rails_application_call("request_url_host")
}

/// `Rails.application.request_url_protocol` — the scheme half, the request's
/// (`https://` behind a TLS-terminating proxy).
fn rails_protocol_expr() -> Expr {
    super::rails_application_call("request_url_protocol")
}

/// The markup the hidden input carries: `record.<field>.to_trix_html`.
///
/// Two things this does NOT do, both because a rich-text attribute is
/// not a column:
///
/// * It does not read `record[:field]`, which is how the other field
///   helpers reach a value. The indexer answers from the attributes
///   hash, and there is no `body` key in it — the markup lives one
///   table over. Only the synthesized reader knows that, so the read
///   is a plain method call.
///
/// * It does not stop at the record. `record.body` is the
///   `ActionText::RichText` ROW; interpolating that prints an object.
///   `to_trix_html` is the accessor Rails itself reaches for here
///   (`value.try(:to_trix_html) || value`), and `has_rich_text`
///   guarantees the reader never returns nil, so the `try` has nothing
///   left to guard.
fn rich_text_markup_read(binding: &FormBuilderBinding, field: Symbol) -> Expr {
    if binding.model_name.is_empty() {
        return Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
    }
    let record_ref = Expr::new(
        Span::synthetic(),
        ExprNode::Var { id: VarId(0), name: binding.record_var.clone() },
    );
    send(
        Some(send(Some(record_ref), field.as_str(), Vec::new(), None, false)),
        "to_trix_html",
        Vec::new(),
        None,
        false,
    )
}

/// `<input type="submit" name="commit" value="<text>" data-disable-with="<text>"<opts>>`
/// — inline expansion of `form.submit [label] [, opts]`. When the
/// positional `label` is omitted, the default text branches on the
/// captured form method: `:patch` → "Update <ModelName>",
/// otherwise → "Create <ModelName>". `<ModelName>` is the
/// capitalized model_name (lowered to a literal at this point).
/// Bare `<%= submit_tag label, opts %>` — the builder-less sibling of
/// `form.submit`, same `<input type="submit" name="commit" …>` shape
/// with Rails' bare default text ("Save changes") instead of the
/// builder's Create/Update branch. Inline-expanded for the same reason
/// the builder methods are: the opts hashes are literal at every call
/// site, and the runtime alternative (the CRuby overlay's
/// `options.each` + `is_a?(Hash)` walk) is the shape the typed
/// runtime refuses. Args split like a builder call: first non-Hash
/// positional = label, first Hash = opts.
pub(super) fn emit_submit_tag(args: &[Expr], ctx: &ViewCtx) -> Vec<Expr> {
    let (positional, opts) = split_args(args, false);
    let label_expr = positional
        .first()
        .copied()
        .cloned()
        .unwrap_or_else(|| lit_str("Save changes".to_string()));
    emit_submit_input(label_expr, opts.as_slice(), ctx)
}

fn emit_submit(
    positional: Option<&Expr>,
    opts: &[(Expr, Expr)],
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let label_expr = match positional {
        Some(lbl) => lbl.clone(),
        None => default_submit_text(binding, ctx),
    };
    emit_submit_input(label_expr, opts, ctx)
}

/// Shared `<input type="submit" …>` emission for `form.submit` and the
/// bare `submit_tag` — label into both `value` and `data-disable-with`,
/// then the compile-time attr expansion.
fn emit_submit_input(label_expr: Expr, opts: &[(Expr, Expr)], ctx: &ViewCtx) -> Vec<Expr> {
    // The label flows into both `value` and `data-disable-with` —
    // wrap it in html_escape once each; the body-typer narrows the
    // result to Str so the surrounding StringInterp stays uniform.
    let escaped_label = view_helpers_call("html_escape", vec![label_expr.clone()]);
    let escaped_data_disable = view_helpers_call("html_escape", vec![label_expr]);
    // Rails' `{ "type" => "submit", "name" => "commit", "value" => value }.update(options)`: an option of one of those
    // names takes its place, where the rest follow.
    // Not a String key too: `append_attr_parts` writes Symbol keys only, so one taken here would drop the default.
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let given = |name: &str| opts.iter().find(|(k, _)| key_of(k).as_deref() == Some(name));
    let mut parts: Vec<InterpPart> = vec![InterpPart::Text { value: "<input".to_string() }];
    for (name, default) in [("type", "submit"), ("name", "commit")] {
        match given(name) {
            Some(pair) => append_attr_parts(&mut parts, std::slice::from_ref(pair)),
            None => parts.push(InterpPart::Text { value: format!(" {name}=\"{default}\"") }),
        }
    }
    match given("value") {
        Some(pair) => append_attr_parts(&mut parts, std::slice::from_ref(pair)),
        None => {
            parts.push(InterpPart::Text { value: " value=\"".to_string() });
            parts.push(InterpPart::Expr { expr: escaped_label });
            parts.push(InterpPart::Text { value: "\"".to_string() });
        }
    }
    let rest: Vec<(Expr, Expr)> =
        opts.iter().filter(|(k, _)| !matches!(key_of(k).as_deref(), Some("type" | "name" | "value"))).cloned().collect();
    // Not before the options: `set_default_disable_with` adds the key after `{ type, name, value }.update(options)`.
    // The caller's `data: { disable_with: … }` stands where it is written, and `false` there writes none.
    let mut own_disable = opts_have_key(&rest, "data-disable-with");
    let rest: Vec<(Expr, Expr)> = rest
        .into_iter()
        .map(|(k, v)| match &*v.node {
            ExprNode::Hash { entries, kwargs } if key_of(&k).as_deref() == Some("data") => {
                let mut entries = entries.clone();
                entries.retain(|(k, v)| {
                    let ours = matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "disable_with")
                        || matches!(&*k.node, ExprNode::Lit { value: Literal::Str { value } } if value.as_str() == "disable_with");
                    own_disable |= ours && !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil });
                    !(ours && matches!(&*v.node, ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } }))
                });
                (k, Expr::new(v.span, ExprNode::Hash { entries, kwargs: *kwargs }))
            }
            _ => (k, v),
        })
        .collect();
    append_attr_parts(&mut parts, &rest);
    if !own_disable {
        parts.push(InterpPart::Text { value: " data-disable-with=\"".to_string() });
        parts.push(InterpPart::Expr { expr: escaped_data_disable });
        parts.push(InterpPart::Text { value: "\"".to_string() });
    }
    parts.push(InterpPart::Text { value: " />".to_string() });
    vec![accumulator_append_call(string_interp(parts), ctx)]
}

/// Default `form.submit` text: `if form_method == :patch then
/// "Update <ModelName>" else "Create <ModelName>"`. Built as an If
/// node referencing the captured `form_method` local so per-record
/// new/edit distinction renders correctly at runtime.
fn default_submit_text(binding: &FormBuilderBinding, ctx: &ViewCtx) -> Expr {
    if binding.model_name.is_empty() || binding.recordless {
        return lit_str(ctx.i18n.submit(&translated_name(&binding.model_name), "submit"));
    }
    let update_text = lit_str(binding.metadata_class(ctx).map(|class| ctx.i18n.submit_for(class, &translated_name(&binding.model_name), "update")).unwrap_or_else(|| ctx.i18n.submit(&translated_name(&binding.model_name), "update")));
    let create_text = lit_str(binding.metadata_class(ctx).map(|class| ctx.i18n.submit_for(class, &translated_name(&binding.model_name), "create")).unwrap_or_else(|| ctx.i18n.submit(&translated_name(&binding.model_name), "create")));
    let method_var_read = Expr::new(
        Span::synthetic(),
        ExprNode::Var {
            id: VarId(0),
            name: binding.form_method_var.clone(),
        },
    );
    let cond = send(
        Some(method_var_read),
        "==",
        vec![lit_sym(Symbol::from("patch"))],
        None,
        false,
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond,
            then_branch: update_text,
            else_branch: create_text,
        },
    )
}

/// Append a list of opts entries to the running `parts` as
/// ` <key>="<escaped_value>"` segments. Class-array opts are
/// pre-simplified via `simplify_class_array`. Non-symbol keys are
/// skipped (not exercised by real fixtures).
fn append_attr_parts(parts: &mut Vec<InterpPart>, opts: &[(Expr, Expr)]) {
    for (k, v) in opts {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
            continue;
        };
        // `data: { confirm: … }` fans out to `data-<key>` attributes at
        // COMPILE time (Rails walks the hash at request time). A
        // non-literal value goes through `nested_tag_attr`, so a nil
        // `confirm` drops the whole attribute instead of rendering
        // `data-confirm=""` (lobsters' link_post passes `confirm`
        // through optionally), and a list is written as JSON.
        // `aria:` fans out by the SAME rule Rails applies to `data:`
        // (`aria: { label: … }` → `aria-label="…"`), and this loop had
        // only ever handled `data`. An `aria:` hash therefore reached
        // the generic branch below and rendered as one attribute whose
        // value was the hash's `to_s` — `aria="{multiline: "true", …}"`,
        // which announces nothing and is not valid markup. campfire
        // labels both its message editors that way, so the composer and
        // the edit box each shipped an unlabelled input.
        if key.as_str() == "data" || key.as_str() == "aria" {
            if let ExprNode::Hash { entries, .. } = &*v.node {
                for (dk, dv) in entries {
                    let ExprNode::Lit { value: Literal::Sym { value: dkey } } = &*dk.node
                    else {
                        continue;
                    };
                    // Rails DASHERIZES the inner key —
                    // `data: { upload_preview_target: … }` renders as
                    // `data-upload-preview-target`, which is what a
                    // Stimulus controller binds to. This loop is
                    // form_builder's own copy of the `data:` rule (see
                    // `attr_parts`, which kebab-cases and which the tag
                    // builder uses); it kept the underscores, so every
                    // multi-word Stimulus target on a form input was
                    // silently inert.
                    let attr_name = format!("{}-{}", key.as_str(), dkey.as_str().replace('_', "-"));
                    if !matches!(&*dv.node, ExprNode::Lit { value: Literal::Nil }) {
                        super::attr_parts::push_nested_attr(parts, &attr_name, dv);
                    }
                }
                continue;
            }
        }
        if let Some(decided) = super::attr_parts::tag_option_parts(key.as_str(), v) {
            parts.extend(decided);
            continue;
        }
        let simplified = if key.as_str() == "class" {
            simplify_class_array(v)
        } else {
            v.clone()
        };
        // Rails' nil-drops-the-attribute rule, shared with the tag
        // builder's loop — see `attr_parts::push_escaped_attr`.
        super::attr_parts::push_escaped_attr(parts, key.as_str(), &simplified);
    }
}

/// Wrap non-literal opts values in `.to_s` so html_escape's
/// String-typed contract is satisfied. Numeric `rows: 4` and similar
/// integer/keyword values flow through this path; the body-typer's
/// per-target emit handles the to_s conversion natively.
fn lit_str_coerce(e: Expr) -> Expr {
    let is_str_lit = matches!(
        &*e.node,
        ExprNode::Lit { value: Literal::Str { .. } },
    );
    if is_str_lit {
        e
    } else {
        send(Some(e), "to_s", Vec::new(), None, false)
    }
}

/// `<record_var>[:<field>]` — read the record's attribute via the
/// abstract indexer on `ActiveRecord::Base`. Matches the shape the
/// retired runtime FormBuilder used (`@model[field]`).
///
/// Why `[]` over `.field()`: Crystal's strict-typing flow analysis
/// treats schema-nullable column readers (`property title : String?`)
/// as if they were non-nilable — the body-typer narrows by column
/// type (`Ty::Str`), and the Crystal emit then wraps the read in
/// `.not_nil!` to bridge the gap. For columns the schema says are
/// nullable (e.g. `t.string "title"` without `null: false`), the
/// `.not_nil!` crashes at runtime on new records where `@title` is
/// genuinely nil. The `[]` form lands as a Send with non-empty args
/// (the field Symbol), which the Crystal emit's not-nil rule skips
/// — restoring the prior runtime FormBuilder's parity behavior. The
/// `optional_value_attr` / `escape_or_empty` runtime helpers accept
/// the resulting nullable / untyped value uniformly.
fn record_field_read(binding: &FormBuilderBinding, field: Symbol, ctx: &ViewCtx) -> Expr {
    let record_ref = Expr::new(
        Span::synthetic(),
        ExprNode::Var {
            id: VarId(0),
            name: binding.record_var.clone(),
        },
    );
    // A non-column attribute (typed_store, `attribute` DSL) has no entry
    // in the record's `[]` indexer — that reads back nil and the field
    // renders with no `value=`. Its synthesized reader is the only way
    // to the value. Columns keep the indexer, which is where their cast
    // lives.
    let is_store_read = ctx
        .store_readers
        .get(binding.metadata_class(ctx).unwrap_or(""))
        .is_some_and(|names| names.contains(field.as_str()));
    let read = if is_store_read {
        send(Some(record_ref.clone()), field.as_str(), Vec::new(), None, false)
    } else {
        send(
            Some(record_ref.clone()),
            "[]",
            vec![lit_sym(field)],
            None,
            false,
        )
    };
    if binding.may_be_falsy {
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: record_ref,
                then_branch: read,
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            },
        )
    } else {
        read
    }
}

/// Extract the Symbol payload from a field-name arg (`:title`).
/// Returns None when the arg isn't a Symbol literal — the macro
/// degenerates to an empty append in that case.
/// The field name from `f.<method> :field` — Rails accepts a String
/// spelling too (lobsters' `f.select "hat_id"`), which used to fall
/// through the Sym-only match and silently collapse the whole control
/// to an empty append.
fn field_symbol(field: Option<&Expr>) -> Option<Symbol> {
    let f = field?;
    match &*f.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

fn dynamic_form_field_method(kind: FormBuilderMethod) -> Option<&'static str> {
    match kind {
        FormBuilderMethod::Label => Some("label"),
        FormBuilderMethod::TextField => Some("text_field"),
        FormBuilderMethod::TextArea => Some("text_area"),
        FormBuilderMethod::PasswordField => Some("password_field"),
        FormBuilderMethod::FileField => Some("file_field"),
        FormBuilderMethod::HiddenField => Some("hidden_field"),
        FormBuilderMethod::CheckBox => Some("check_box"),
        FormBuilderMethod::RadioButton => Some("radio_button"),
        FormBuilderMethod::Select => Some("select"),
        FormBuilderMethod::UrlField => Some("url_field"),
        FormBuilderMethod::EmailField => Some("email_field"),
        FormBuilderMethod::NumberField => Some("number_field"),
        FormBuilderMethod::RangeField => Some("range_field"),
        FormBuilderMethod::SearchField => Some("search_field"),
        FormBuilderMethod::TelephoneField => Some("telephone_field"),
        FormBuilderMethod::ColorField => Some("color_field"),
        FormBuilderMethod::DatetimeLocalField => Some("datetime_local_field"),
        FormBuilderMethod::DateField => Some("date_field"),
        FormBuilderMethod::MonthField => Some("month_field"),
        FormBuilderMethod::WeekField => Some("week_field"),
        FormBuilderMethod::TimeField => Some("time_field"),
        FormBuilderMethod::RichTextArea
        | FormBuilderMethod::Submit
        | FormBuilderMethod::Button
        | FormBuilderMethod::FieldsFor
        | FormBuilderMethod::CollectionSelect
        | FormBuilderMethod::GroupedCollectionSelect
        | FormBuilderMethod::CollectionCheckBoxes
        | FormBuilderMethod::TimeSelect
        | FormBuilderMethod::DateSelect => None,
    }
}

/// What stands for a field's name while it is written.
const FIELD_NAME_MARK: &str = "rhfieldmark";

/// The locals named for the marked field, by its number: one inside a label's block would write over the label's.
fn own_locals(e: &mut Expr, seq: usize) {
    let numbered = |name: &mut Symbol| {
        if name.as_str().contains(FIELD_NAME_MARK) {
            // Not `rh_…`, which a field written out names its own.
            *name = Symbol::from(format!("rhnamed{seq}_{}", name.as_str().replace(FIELD_NAME_MARK, "field")));
        }
    };
    match &mut *e.node {
        ExprNode::Var { name, .. } => numbered(name),
        ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, .. } => numbered(name),
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| own_locals(c, seq));
}

/// Whether `e` reads the record, or anything else, by the marked name.
fn reads_marked(e: &Expr) -> bool {
    let named = match &*e.node {
        ExprNode::Send { method, .. } => method.as_str().contains(FIELD_NAME_MARK),
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().contains(FIELD_NAME_MARK),
        _ => false,
    };
    let mut found = named;
    e.node.for_each_child(&mut |c| found |= reads_marked(c));
    found
}

/// `ctx` where the marked name is a column like `column` of `class`, for a field that asks what kind its column is.
fn marked_as(column: &str, class: &str, ctx: &ViewCtx) -> ViewCtx {
    let mut out = ctx.clone();
    for kinds in [&mut out.scalar_columns, &mut out.kept_empty_columns, &mut out.time_columns, &mut out.bool_readers, &mut out.int_readers, &mut out.store_readers] {
        let Some(mut names) = kinds.get(class).filter(|names| names.contains(column)).cloned() else { continue };
        names.insert(FIELD_NAME_MARK.to_string());
        // This class's alone: a field that reads another's differs from the one it is compared with, and is not taken.
        *kinds = std::rc::Rc::new([(class.to_string(), names)].into_iter().collect());
    }
    out
}

/// Whether `e` calls a method of the marked name, which no value read when the page renders can stand for.
fn calls_marked(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str().contains(FIELD_NAME_MARK));
    e.node.for_each_child(&mut |c| found |= calls_marked(c));
    found
}

/// A field that reads nothing of the record takes its name when the page renders. One that does is a choice between the
/// columns the name can be, each read as its own type.
fn emit_field_named_at_render(field: &Expr, texted: bool, binding: &FormBuilderBinding, ctx: &ViewCtx, write: impl Fn(Expr, &ViewCtx) -> Vec<Expr>) -> Vec<Expr> {
    // Not one name for all: a field written inside another's options would take the outer one's place.
    let seq = ctx.temp_seq.get();
    ctx.temp_seq.set(seq + 1);
    let local = Symbol::from(format!("rh_field_name_{seq}"));
    let var = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: local.clone() });
    let assign = |name: &Symbol, value: Expr| Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() }, value },
    );
    let read = super::predicates::rewrite_predicates_in(&super::walker::rewrite_helpers_in_expr(field, ctx), ctx);
    let bind = assign(&local, send(Some(read), "to_s", vec![], None, false));
    let named = |mut written: Vec<Expr>| {
        let escaped = Symbol::from(format!("rh_field_attr_{seq}"));
        let attr = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: escaped.clone() });
        written.iter_mut().for_each(|statement| mark_text(statement, FIELD_NAME_MARK, &var(), &attr));
        written.iter_mut().for_each(|statement| own_locals(statement, seq));
        // `Tags::Base#sanitized_method_name`.
        let shown = send(Some(var()), "delete_suffix", vec![lit_str("?".to_string())], None, true);
        let mut out = vec![assign(&escaped, view_helpers_call("html_escape", vec![shown]))];
        out.extend(written);
        out
    };
    let mark = || super::lit_sym(Symbol::from(FIELD_NAME_MARK));
    let marked = texted.then(|| write(mark(), ctx));
    if let Some(written) = marked.as_ref().filter(|written| !written.iter().any(reads_marked)) {
        let mut out = vec![bind];
        out.extend(named(written.clone()));
        return out;
    }
    // A label's branch is one piece of text, where a field's is all it writes.
    let most = if texted { 24 } else { 100 };
    let columns = (!binding.recordless).then(|| binding.metadata_class(ctx)).flatten().and_then(|class| ctx.column_names.get(class));
    let mut names: Vec<&String> = columns.into_iter().flatten().filter(|column| may_be(field, column)).collect();
    names.sort();
    // The columns whose field is one marked field but for the name: one branch reads whichever of them it is, `record[name]`.
    let mut kinds: Vec<(Vec<&String>, Option<Vec<Expr>>, String)> = Vec::new();
    for name in &names {
        let own = marked.is_some().then(|| format!("{:?}", write(super::lit_sym(Symbol::from(name.as_str())), ctx)));
        if let Some(own) = &own
            && let Some((alike, ..)) = kinds.iter_mut().find(|(_, written, text)| written.is_some() && text.replace(FIELD_NAME_MARK, name) == *own)
        {
            alike.push(name);
            continue;
        }
        let written = own.as_ref().zip(binding.metadata_class(ctx)).map(|(_, class)| write(mark(), &marked_as(name, class, ctx)));
        let text = written.as_ref().map(|w| format!("{w:?}")).unwrap_or_default();
        let shared = written.filter(|w| !w.iter().any(calls_marked) && own.is_some_and(|own| text.replace(FIELD_NAME_MARK, name) == own));
        kinds.push((vec![name], shared, text));
    }
    if names.is_empty() || kinds.len() > most {
        let why = if names.is_empty() { "no column of the form's model is known to have it" } else { "too many of the model's columns could have it" };
        crate::emit::diagnostics::push(crate::diagnostic::Diagnostic::unsupported(
            field.span,
            None,
            Symbol::from("form builder field"),
            format!("a field name worked out at render: {why}"),
        ));
        return vec![accumulator_append_call(lit_str(String::new()), ctx)];
    }
    let unknown = string_interp(vec![
        InterpPart::Text { value: "undefined method '".to_string() },
        InterpPart::Expr { expr: var() },
        InterpPart::Text { value: "' for the form's record".to_string() },
    ]);
    let error = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("NoMethodError")] });
    let raised = send(None, "raise", vec![error, unknown], None, true);
    let chosen = kinds.into_iter().rev().fold(raised, |rest, (alike, written, _)| {
        let (cond, body) = match (alike.as_slice(), written) {
            ([name], _) => (send(Some(var()), "==", vec![lit_str(name.to_string())], None, false), write(super::lit_sym(Symbol::from(name.as_str())), ctx)),
            (names, written) => {
                let columns = names.iter().map(|name| lit_str(name.to_string())).collect();
                let columns = Expr::new(Span::synthetic(), ExprNode::Array { elements: columns, style: Default::default() });
                (send(Some(columns), "include?", vec![var()], None, true), named(written.unwrap_or_default()))
            }
        };
        Expr::new(
            Span::synthetic(),
            ExprNode::If { cond, then_branch: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: body }), else_branch: rest },
        )
    });
    vec![bind, chosen]
}

/// Whether `field` may work out to `column`: `"reader#{i}_id"` to any that starts and ends so.
fn may_be(field: &Expr, column: &str) -> bool {
    let parts = match &*field.node {
        ExprNode::StringInterp { parts } => parts,
        ExprNode::Send { recv: Some(recv), method, args, .. } if args.is_empty() && matches!(method.as_str(), "to_sym" | "to_s") => return may_be(recv, column),
        _ => return true,
    };
    let mut rest = column;
    let mut open = false;
    for (at, part) in parts.iter().enumerate() {
        match part {
            InterpPart::Expr { .. } => open = true,
            InterpPart::Text { value } if !open => match rest.strip_prefix(value.as_str()) {
                Some(after) => rest = after,
                None => return false,
            },
            InterpPart::Text { value } if at + 1 == parts.len() => return rest.ends_with(value.as_str()),
            InterpPart::Text { value } => match rest.find(value.as_str()) {
                Some(found) => {
                    rest = &rest[found + value.len()..];
                    open = false;
                }
                None => return false,
            },
        }
    }
    open || rest.is_empty()
}

fn emit_dynamic_form_field(
    method_name: &str,
    field: &Expr,
    rest_args: &[Expr],
    errors: bool,
    binding: &FormBuilderBinding,
    ctx: &ViewCtx,
) -> Vec<Expr> {
    let rw = |e: &Expr| {
        super::predicates::rewrite_predicates_in(
            &super::walker::rewrite_helpers_in_expr(e, ctx),
            ctx,
        )
    };
    let record_expr = if binding.valueless() {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })
    } else {
        Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: VarId(0), name: binding.record_var.clone() },
        )
    };
    let rest_array = Expr::new(
        Span::synthetic(),
        ExprNode::Array {
            elements: rest_args.iter().map(rw).collect(),
            style: Default::default(),
        },
    );
    let call = view_helpers_call(
        "form_builder_field",
        vec![
            lit_str(method_name.to_string()),
            lit_str(binding.model_name.clone()),
            lit_str(binding.id_prefix.clone()),
            record_expr,
            rw(field),
            rest_array,
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: errors } }),
        ],
    );
    vec![accumulator_append_call(call, ctx)]
}

/// Build a `StringInterp` Expr node from the assembled parts.
/// Collapses adjacent Text segments so the emitted body reads as
/// one literal where the static prefix and suffix would otherwise
/// chain through multiple no-op InterpParts.
fn string_interp(parts: Vec<InterpPart>) -> Expr {
    let mut merged: Vec<InterpPart> = Vec::new();
    for p in parts {
        match (&p, merged.last_mut()) {
            (
                InterpPart::Text { value: rhs },
                Some(InterpPart::Text { value: lhs }),
            ) => {
                lhs.push_str(rhs);
            }
            _ => merged.push(p),
        }
    }
    Expr::new(
        Span::synthetic(),
        ExprNode::StringInterp { parts: merged },
    )
}

fn simplify_class_array(v: &Expr) -> Expr {
    let ExprNode::Array { .. } = &*v.node else {
        return v.clone();
    };
    let mut pieces = Vec::new();
    flatten_class_pieces(v, &mut pieces);
    // A token is its text, and the condition it renders under when that is only known at render time.
    let mut tokens: Vec<(String, Option<Expr>)> = Vec::new();
    for piece in &pieces {
        match &*piece.node {
            ExprNode::Lit { value: Literal::Str { value } } => {
                if !value.trim().is_empty() {
                    tokens.push((value.clone(), None));
                }
            }
            ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil } => {}
            ExprNode::Hash { entries, .. } => {
                for (k, val) in entries {
                    let key = match &*k.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
                        ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
                        _ => return view_helpers_call("class_names", pieces),
                    };
                    if key.trim().is_empty() {
                        continue;
                    }
                    match &*val.node {
                        ExprNode::Lit { value: Literal::Bool { value: true } } => tokens.push((key, None)),
                        ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil } => {}
                        _ => tokens.push((key, Some(val.clone()))),
                    }
                }
            }
            _ => return view_helpers_call("class_names", pieces),
        }
    }
    if tokens.iter().all(|(_, cond)| cond.is_none()) {
        let text = tokens.into_iter().map(|(t, _)| t).collect::<Vec<_>>().join(" ");
        return Expr::new(v.span, ExprNode::Lit { value: Literal::Str { value: text } });
    }
    // Not `class_names` here: a conditional token's separator rides with it, which every target can render without a runtime helper
    let Some((head, None)) = tokens.first().cloned() else {
        return view_helpers_call("class_names", pieces);
    };
    let mut parts = vec![InterpPart::Text { value: head }];
    for (text, cond) in tokens.into_iter().skip(1) {
        match cond {
            None => parts.push(InterpPart::Text { value: format!(" {text}") }),
            Some(cond) => parts.push(InterpPart::Expr {
                expr: Expr::new(
                    Span::synthetic(),
                    ExprNode::If { cond, then_branch: lit_str(format!(" {text}")), else_branch: lit_str(String::new()) },
                ),
            }),
        }
    }
    string_interp(parts)
}

fn flatten_class_pieces(v: &Expr, out: &mut Vec<Expr>) {
    match &*v.node {
        ExprNode::Array { elements, .. } => {
            for e in elements {
                flatten_class_pieces(e, out);
            }
        }
        _ => out.push(v.clone()),
    }
}

#[cfg(test)]
mod button_open_parts_tests {
    use super::*;

    fn opt(key: &str, value: &str) -> (Expr, Expr) {
        (
            Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Sym { value: Symbol::from(key) } },
            ),
            lit_str(value.to_string()),
        )
    }

    /// The attribute NAMES the open tag renders, in order. Values are
    /// interpolation parts, so only the literal text carries them.
    fn attr_names(opts: &[(Expr, Expr)]) -> Vec<String> {
        let text: String = button_open_parts(opts)
            .iter()
            .map(|p| match p {
                InterpPart::Text { value } => value.clone(),
                InterpPart::Expr { .. } => "\u{0}".to_string(),
            })
            .collect();
        let mut out = Vec::new();
        for chunk in text.split('=') {
            if let Some(name) = chunk.rsplit(|c: char| c == '"' || c == '\u{0}' || c == ' ' || c == '<').next() {
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
                    out.push(name.to_string());
                }
            }
        }
        out
    }

    /// Rails seeds `{ "name" => "button", "type" => "submit" }` and
    /// merges the caller's options into it.
    #[test]
    fn the_defaults_lead_when_the_caller_names_neither() {
        assert_eq!(attr_names(&[opt("class", "btn")]), vec!["name", "type", "class"]);
    }

    /// `merge!` keeps the RECEIVER's slot for a key already present, so
    /// `type` renders SECOND however the caller ordered it. campfire
    /// writes `class:` before `type:` at three sites.
    #[test]
    fn a_caller_type_keeps_rails_slot_rather_than_its_own_position() {
        assert_eq!(
            attr_names(&[opt("class", "btn"), opt("type", "submit")]),
            vec!["name", "type", "class"],
            "a caller-supplied `type` replaces the default in place, it does not append"
        );
    }

    /// The same rule for `name`, and here it is a BEHAVIOUR difference:
    /// appending emitted the attribute twice and a browser takes the
    /// first, so campfire's sign-in form posted `button=` where Rails
    /// posts `log_in=`.
    #[test]
    fn a_caller_name_replaces_the_default_instead_of_duplicating_it() {
        let names = attr_names(&[opt("class", "btn"), opt("name", "log_in")]);
        assert_eq!(names.iter().filter(|n| n.as_str() == "name").count(), 1, "{names:?}");
        assert_eq!(names, vec!["name", "type", "class"]);
    }
}
