//! `validates` / `validates_*_of` option parsing.
//!
//! Recognized rules become `Validation` items. An option this build
//! does not lower is a warning and a survey gap. In a rule's own options
//! it drops that rule, and the call keeps its other rules, as Rails runs
//! each validator on its own. Outside them (a call-level `if:`,
//! `allow_nil:`, `message:`) it reaches every rule, and the call is
//! dropped. A message option drops nothing: the rule runs with its
//! default message.

use ruby_prism::Node;

use crate::Symbol;
use crate::dialect::{Comment, ModelBodyItem};
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, Literal};
use crate::span::Span;
use crate::ty::Ty;

use super::super::IngestError;
use super::super::util::{string_value, symbol_value};

use crate::ingest::prism_api::PrismLocation;
pub(super) fn validation_items(
    parsed: Vec<crate::dialect::Validation>,
    leading_comments: Vec<Comment>,
    span: Span,
) -> Vec<ModelBodyItem> {
    parsed
        .into_iter()
        .enumerate()
        .map(|(i, validation)| ModelBodyItem::Validation {
            validation,
            // The declaration's comments belong to the first of the
            // items it expands to.
            leading_comments: if i == 0 {
                leading_comments.clone()
            } else {
                Vec::new()
            },
            leading_blank_line: false,
            span,
        })
        .collect()
}

/// Which `validates` spelling `parse_validates_call` is reading.
#[derive(Clone, Copy)]
pub(super) enum ValidatesKind {
    /// `validates :attr, presence: true, numericality: { … }`.
    Map,
    Numericality,
    Inclusion,
    Exclusion,
    Format,
}

pub(super) enum ParsedValidates {
    /// The call's lowered rules, without any it reported as a gap.
    /// Empty rules are a real no-op (`presence: false`), not a dropped
    /// validator.
    Modeled(Vec<crate::dialect::Validation>),
    /// A gap outside the rules, or in every one of them. The call is not
    /// a `Validation` and not an `Unknown` re-warning: a condition must
    /// not become an unconditional check.
    Gap,
    /// Not a shape this parser claims (`validates` with a block). The
    /// call stays on the unsupported-DSL ledger.
    Decline,
    /// The lowered rules, and some keys that name no built-in
    /// validator (`domain: true` for an app's `DomainValidator`): the rules
    /// that are, those keys, and the lowered rules' keys. Which keys name an
    /// app validator is known only once the whole app is ingested
    /// (`ingest::each_validator`), which lowers them or reports them.
    Custom(Vec<crate::dialect::Validation>, Vec<String>, Vec<String>),
}

struct BuiltRule {
    prepend: bool,
    rule: crate::dialect::ValidationRule,
    if_cond: Option<Expr>,
    unless_cond: Option<Expr>,
    /// `on:` in the rule's own hash, which wins over the call-level one:
    /// `None` unset, `Some(guard)` as `context_guard` reads it.
    on_guard: Option<Option<Expr>>,
    /// A call-level `allow_nil: true` on a rule that stores no flag of its
    /// own (presence, inclusion, exclusion): the rule runs only when the
    /// attribute is not nil.
    nil_skip: bool,
    /// The same for `allow_blank: true`: the rule runs only when the
    /// attribute is not blank (nil, `""`, `"  "`).
    blank_skip: bool,
    /// A literal String `message:` in the rule's own hash.
    message: Option<String>,
    /// A literal Symbol `message:` in the rule's own hash (I18n key override).
    message_key: Option<Symbol>,
    /// The key of an `I18n.t(…)` `message:`.
    message_translation: Option<String>,
    /// The rule's own hash named `allow_nil:` / `allow_blank:`, which
    /// wins over the call-level option (Rails merges the call's options
    /// under each validator's own).
    own_allow_nil: bool,
    own_allow_blank: bool,
    /// Message options this build does not lower (`too_long:`, a Proc
    /// `message:`). The rule still runs, with its default message: it
    /// accepts and rejects the records Rails does, and only the error
    /// text differs, where dropping it would save records Rails rejects.
    message_gaps: Vec<String>,
}

impl BuiltRule {
    fn bare(rule: crate::dialect::ValidationRule) -> Self {
        Self {
            prepend: false,
            rule,
            if_cond: None,
            unless_cond: None,
            on_guard: None,
            nil_skip: false,
            blank_skip: false,
            message: None,
            message_key: None,
            message_translation: None,
            own_allow_nil: false,
            own_allow_blank: false,
            message_gaps: Vec::new(),
        }
    }

    /// The rule as a gap: its options, and the message options it would
    /// have run without.
    fn gap(mut self, mut gaps: Vec<String>) -> RuleParse {
        gaps.append(&mut self.message_gaps);
        RuleParse::Gap(gaps)
    }
}

enum RuleParse {
    /// `presence: false` — Rails adds no validator.
    Skip,
    Rule(BuiltRule),
    Gap(Vec<String>),
}

/// A mixed call registers every rule in Hash order, before callback scheduling.
/// Expand one key at a time so an app validator occupies its written position
/// beside built-ins, even though its class is resolved later in ingest.
pub(super) fn split_custom_call(
    call: &ruby_prism::CallNode<'_>,
    owner: &crate::ClassId,
    file: &str,
    leading_comments: Vec<Comment>,
    class_consts: &super::ClassConsts,
    custom: &[String],
    kept: &[String],
) -> super::IngestResult<Vec<ModelBodyItem>> {
    let text = |node: &Node<'_>| String::from_utf8_lossy(node.location().as_slice()).into_owned();
    let mut shared = Vec::new();
    let mut rules = Vec::new();
    for arg in call.arguments().unwrap().arguments().iter() {
        if let Some(elements) = hash_elements(&arg) {
            for el in elements.iter() {
                let Some(assoc) = el.as_assoc_node() else { continue };
                let Some(key) = symbol_value(&assoc.key()) else { continue };
                if custom.contains(&key) || kept.contains(&key) {
                    rules.push((el.location().start_offset(), text(&el)));
                } else if matches!(key.as_str(), "if" | "unless" | "on" | "allow_nil" | "allow_blank") {
                    shared.push(text(&el));
                }
            }
        } else {
            shared.push(text(&arg));
        }
    }
    let mut items = Vec::new();
    for (offset, rule) in rules {
        let source = format!("{}validates {}, {}", " ".repeat(offset), shared.join(", "), rule);
        let parsed = super::super::prism::parse_silent(source.as_bytes());
        let root = parsed.node();
        let statement = root.as_program_node().unwrap().statements().body().iter().next().unwrap();
        let comments = if items.is_empty() { leading_comments.clone() } else { Vec::new() };
        let split = super::ingest_model_body_items(&statement, owner, file, comments, None, class_consts)?;
        for item in &split {
            if let ModelBodyItem::Unknown { expr, .. } = item {
                super::super::each_validator::keep_diagnostic_context(expr.span, custom, kept);
            }
        }
        items.extend(split);
    }
    Ok(items)
}

/// The attribute names a `*CONST` splat expands to: a list constant the
/// class body folds (`%i[a b]`, `%w[a b]`, `.freeze`d or not) whose every
/// element is a Symbol or a String.
fn splat_names(node: &Node<'_>, class_consts: &super::ClassConsts) -> Option<Vec<Symbol>> {
    class_consts
        .list(node)?
        .into_iter()
        .map(|lit| match lit {
            Literal::Sym { value } => Some(value),
            Literal::Str { value } => Some(Symbol::from(value.as_str())),
            _ => None,
        })
        .collect()
}

pub(super) fn parse_validates_call(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    kind: ValidatesKind,
    class_consts: &super::ClassConsts,
) -> ParsedValidates {
    use crate::dialect::{Validation, ValidationRule};
    if call.block().is_some() {
        return ParsedValidates::Decline;
    }
    let Some(args) = call.arguments() else {
        return ParsedValidates::Decline;
    };
    let span = Span {
        file: super::super::sources::file_id(file),
        start: call.location().start_offset() as u32,
        end: call.location().end_offset() as u32,
    };
    let method = match kind {
        ValidatesKind::Map => "validates",
        ValidatesKind::Numericality => "validates_numericality_of",
        ValidatesKind::Inclusion => "validates_inclusion_of",
        ValidatesKind::Exclusion => "validates_exclusion_of",
        ValidatesKind::Format => "validates_format_of",
    };

    let mut attrs: Vec<Symbol> = Vec::new();
    let mut option_node: Option<Node<'_>> = None;
    let mut gaps: Vec<String> = Vec::new();
    // Keys naming no built-in validator: an app's `EachValidator`, maybe.
    let mut custom: Vec<String> = Vec::new();
    // A rule this build does not lower, by key, with its options' gaps.
    let mut rule_gaps: Vec<(String, Vec<String>)> = Vec::new();
    // The keys of the lowered rules, for the gaps' warnings.
    let mut kept: Vec<String> = Vec::new();
    for arg in args.arguments().iter() {
        if let Some(name) = super::super::util::symbol_or_string_value(&arg) {
            attrs.push(Symbol::from(name.as_str()));
            continue;
        }
        // `validates(*FIELDS, presence: true)` with `FIELDS = %i[a b]` in
        // the class body: Ruby expands the splat into the attribute names.
        if let Some(splat) = arg.as_splat_node() {
            if let Some(names) = splat.expression().and_then(|e| splat_names(&e, class_consts)) {
                attrs.extend(names);
            } else {
                gaps.push("argument".to_string());
            }
            continue;
        }
        if hash_elements(&arg).is_some() {
            if option_node.is_some() {
                gaps.push("options".to_string());
            } else {
                option_node = Some(arg);
            }
            continue;
        }
        gaps.push("argument".to_string());
    }

    let mut allow_blank = false;
    let mut allow_nil: Option<bool> = None;
    let mut call_if_cond: Option<Expr> = None;
    let mut call_unless_cond: Option<Expr> = None;
    // `on: :create` / `:update`: a guard ANDed into every rule's `if`.
    let mut on_guard: Option<Expr> = None;
    let mut drafts: Vec<BuiltRule> = Vec::new();

    if let Some(node) = &option_node {
        let elements = hash_elements(node).unwrap();
        match kind {
            ValidatesKind::Map => {
                for el in elements.iter() {
                    let Some(assoc) = el.as_assoc_node() else {
                        gaps.push("options".to_string());
                        continue;
                    };
                    let Some(key) = symbol_value(&assoc.key()) else {
                        gaps.push("options".to_string());
                        continue;
                    };
                    let value = assoc.value();
                    match key.as_str() {
                        "allow_blank" => match super::super::util::bool_value(&value) {
                            Some(true) => allow_blank = true,
                            Some(false) => {}
                            None => gaps.push("allow_blank".to_string()),
                        },
                        "allow_nil" => match super::super::util::bool_value(&value) {
                            Some(flag) => allow_nil = Some(flag),
                            None => gaps.push("allow_nil".to_string()),
                        },
                        "if" => push_condition(&value, file, &mut call_if_cond, "if", &mut gaps),
                        "unless" => {
                            push_condition(&value, file, &mut call_unless_cond, "unless", &mut gaps)
                        }
                        "on" => match context_guard(&value) {
                            Some(guard) => on_guard = guard,
                            None => gaps.push(key),
                        },
                        "strict" | "message" => gaps.push(key),
                        other => match parse_validator(other, &value, file, class_consts) {
                            RuleParse::Skip => {}
                            RuleParse::Rule(built) => {
                                kept.push(other.to_string());
                                drafts.push(built);
                            }
                            RuleParse::Gap(more) if !BUILT_IN_VALIDATORS.contains(&other) && more == [other] => {
                                custom.push(other.to_string())
                            }
                            // A gap in the rule's own options drops that
                            // rule, not the call. Dropping just the option
                            // would not do: without `conditions:` a
                            // uniqueness rule rejects records Rails accepts.
                            RuleParse::Gap(more) => rule_gaps.push((other.to_string(), more)),
                        },
                    }
                }
            }
            ValidatesKind::Numericality | ValidatesKind::Inclusion | ValidatesKind::Exclusion | ValidatesKind::Format => {
                parse_of_options(
                    kind,
                    &elements,
                    file,
                    &mut allow_blank,
                    &mut allow_nil,
                    &mut call_if_cond,
                    &mut call_unless_cond,
                    &mut on_guard,
                    &mut drafts,
                    &mut gaps,
                    class_consts,
                );
            }
        }
    } else if matches!(kind, ValidatesKind::Numericality) && gaps.is_empty() && !attrs.is_empty() {
        // `validates_numericality_of :price` is `numericality: true`.
        drafts.push(BuiltRule::bare(NumericBounds::default().rule(false, None, None, None)));
    } else if !matches!(kind, ValidatesKind::Map) && !attrs.is_empty() {
        gaps.push(match kind {
            ValidatesKind::Inclusion => "inclusion".to_string(),
            ValidatesKind::Exclusion => "exclusion".to_string(),
            ValidatesKind::Format => "format".to_string(),
            ValidatesKind::Numericality | ValidatesKind::Map => "options".to_string(),
        });
    }

    // Uniqueness, Numericality and Format store both flags, so a call-level
    // one applies to them (below) rather than refusing the call.
    let is_uniqueness = |draft: &BuiltRule| matches!(draft.rule, ValidationRule::Uniqueness { .. });
    let stores_flags = |draft: &BuiltRule| {
        matches!(draft.rule, ValidationRule::Numericality { .. } | ValidationRule::Format { .. })
    };
    // Acceptance stores `allow_nil` (below); `allow_blank` stays the gap.
    let stores_nil = |draft: &BuiltRule| matches!(draft.rule, ValidationRule::Acceptance { .. });
    // Call-level `allow_blank: true` on a rule that stores no flag of its
    // own: Rails skips a blank value for every validator in the call, so
    // the rule runs only when the value is not blank. Its own option wins.
    if allow_blank {
        for draft in &mut drafts {
            if !blank_safe(&draft.rule) && !is_uniqueness(draft) && !stores_flags(draft) && !draft.own_allow_blank {
                draft.blank_skip = true;
            }
        }
    }
    // Call-level `allow_nil: true` is Rails' skip-when-nil for every
    // validator in the call. Length, Uniqueness, Numericality and Format store it, and
    // Presence skips nil (`nil_skip` below). The other
    // rules this build lowers reject nil, so applying them would reject
    // records Rails accepts.
    if allow_nil == Some(true) {
        for draft in &mut drafts {
            if !matches!(draft.rule, ValidationRule::Length { .. } | ValidationRule::Presence)
                && !is_uniqueness(draft)
                && !stores_flags(draft)
                && !stores_nil(draft)
                && !draft.own_allow_nil
            {
                draft.nil_skip = true;
            }
        }
    }

    // A gap outside the rules (a call-level condition, `allow_nil:`,
    // `message:`, an argument) reaches every rule, so it drops the call.
    // The rules' own gaps and the custom keys are reported with it.
    if !gaps.is_empty() || (attrs.is_empty() && !rule_gaps.is_empty()) {
        let lost: Vec<String> = kept.iter().chain(&custom).cloned().collect();
        gaps.extend(custom);
        gaps.extend(rule_gaps.into_iter().flat_map(|(_, more)| more));
        gaps.extend(drafts.into_iter().flat_map(|draft| draft.message_gaps));
        gaps.sort();
        gaps.dedup();
        let note = if lost.is_empty() { String::new() } else { format!("; the whole call is dropped, including {}", rule_list(&lost)) };
        record_validation_gaps(file, span, method, &attrs, &gaps, None, &note);
        return ParsedValidates::Gap;
    }
    if attrs.is_empty() {
        return ParsedValidates::Decline;
    }
    let others: Vec<String> = kept.iter().chain(&custom).cloned().collect();
    let all_dropped = drafts.is_empty() && custom.is_empty() && !rule_gaps.is_empty();
    for (key, mut more) in rule_gaps {
        more.sort();
        more.dedup();
        record_validation_gaps(file, span, method, &attrs, &more, None, &dropped_rule_note(&key, &others));
    }
    for draft in &drafts {
        record_validation_gaps(file, span, method, &attrs, &draft.message_gaps, Some(MESSAGE_GAP), "");
    }
    if all_dropped {
        return ParsedValidates::Gap;
    }

    if allow_blank {
        drafts.retain(|draft| !matches!(draft.rule, ValidationRule::Presence));
    }
    for draft in &mut drafts {
        let (own_nil, own_blank) = (draft.own_allow_nil, draft.own_allow_blank);
        if let ValidationRule::Uniqueness { allow_nil: nil_slot, allow_blank: blank_slot, .. } = &mut draft.rule {
            if let (Some(flag), false) = (allow_nil, own_nil) {
                *nil_slot = flag;
            }
            if allow_blank && !own_blank {
                *blank_slot = true;
            }
        }
    }
    // Presence under a call-level `allow_nil: true`: Rails' EachValidator
    // skips nil, so presence checks only a non-nil value for blank. The
    // rule's own `allow_nil: false` wins (Rails merges the call's options
    // under the validator's own), and presence then rejects nil.
    if allow_nil == Some(true) {
        for draft in &mut drafts {
            if matches!(draft.rule, ValidationRule::Presence) && !draft.own_allow_nil {
                draft.nil_skip = true;
            }
        }
    }
    if let Some(flag) = allow_nil {
        for draft in &mut drafts {
            if let ValidationRule::Length { allow_nil: slot, .. }
            | ValidationRule::Numericality { allow_nil: slot, .. }
            | ValidationRule::Format { allow_nil: slot, .. }
            | ValidationRule::Acceptance { allow_nil: slot, .. } = &mut draft.rule
            {
                if slot.is_none() {
                    *slot = Some(flag);
                }
            }
        }
    }
    // A call-level `allow_blank:` reaches the numericality and format
    // validators as Rails passes it, under the validator's own key.
    if allow_blank {
        for draft in &mut drafts {
            if let ValidationRule::Numericality { allow_blank: slot, .. } | ValidationRule::Format { allow_blank: slot, .. } =
                &mut draft.rule
            {
                if slot.is_none() {
                    *slot = Some(true);
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut prepended = Vec::new();
    for (attr_index, attr) in attrs.iter().enumerate() {
        if drafts.is_empty() {
            out.push(Validation {
                prepend: false,
                attribute: attr.clone(),
                rules: Vec::new(),
                if_cond: and_guard(on_guard.clone(), call_if_cond.clone()),
                unless_cond: call_unless_cond.clone(),
                message: None,
                message_key: None,
                message_translation: None,
            });
            continue;
        }
        let mut grouped: Option<Validation> = None;
        for (rule_index, draft) in drafts.iter().enumerate() {
            // A condition inside the rule hash replaces the call-level
            // one for that key — the other key still merges in.
            // The rule's own `on:` replaces the call's, as Rails merges the
            // call's options under each validator's own.
            let rule_on = draft.on_guard.clone().unwrap_or_else(|| on_guard.clone());
            let rule_on = if draft.nil_skip { and_guard(Some(not_nil(attr)), rule_on) } else { rule_on };
            let rule_on = if draft.blank_skip { and_guard(Some(not_blank(attr)), rule_on) } else { rule_on };
            let if_cond = and_guard(rule_on, draft.if_cond.clone().or_else(|| call_if_cond.clone()));
            let unless_cond = draft.unless_cond.clone().or_else(|| call_unless_cond.clone());
            let validation = Validation {
                prepend: draft.prepend,
                attribute: attr.clone(),
                rules: vec![draft.rule.clone()],
                if_cond: if_cond.clone(),
                unless_cond: unless_cond.clone(),
                message: draft.message.clone(),
                message_key: draft.message_key.clone(),
                message_translation: draft.message_translation.clone(),
            };
            if draft.prepend {
                prepended.push((rule_index, std::cmp::Reverse(attr_index), validation));
                continue;
            }
            if let Some(current) = grouped.as_mut() {
                if current.if_cond == if_cond
                    && current.unless_cond == unless_cond
                    && current.message == draft.message
                    && current.message_key == draft.message_key
                    && current.message_translation == draft.message_translation
                {
                    current.rules.push(draft.rule.clone());
                    continue;
                }
                out.push(grouped.take().unwrap());
            }
            grouped = Some(validation);
        }
        if let Some(validation) = grouped {
            out.push(validation);
        }
    }
    // A validator registers once for all its attributes. The scheduler reverses
    // callbacks, so reverse its attribute expansion here to keep those together.
    prepended.sort_by_key(|(rule, attr, _)| (*rule, *attr));
    out.extend(prepended.into_iter().map(|(_, _, validation)| validation));
    if custom.is_empty() {
        ParsedValidates::Modeled(out)
    } else {
        ParsedValidates::Custom(out, custom, kept)
    }
}

/// The validators Rails defines for a `validates` key, whether or not
/// this parser lowers them: never an app's `EachValidator`.
const BUILT_IN_VALIDATORS: &[&str] =
    &["presence", "absence", "acceptance", "length", "numericality", "inclusion", "exclusion", "uniqueness", "format", "comparison", "confirmation", "associated"];

/// `message: "…"` in a validator's own hash: Rails' text in place of the
/// default (after a model-specific translation, which the message lookup
/// still prefers). Only a literal String whose every `%{name}` the rule's
/// errors always supply: `value`, `attribute`, `model`, and `count` where
/// every error of the rule carries one (`counted`). Rails raises
/// `I18n::MissingInterpolationArgument` for any other name when the
/// message renders (`%{count}` on numericality's "is not a number"). A
/// Symbol (an i18n key), a Proc, or an interpolated Ruby String stays the
/// gap.
/// The key of `I18n.t("a.b")`. The class body asks it as the class loads, so the text is the default locale's whatever the
/// request's is. Not with options: a `count:` or a `default:` chooses the text.
fn translated_message(value: &Node<'_>) -> Option<String> {
    let call = value.as_call_node()?;
    let of_i18n = call.receiver().and_then(|r| r.as_constant_read_node()).is_some_and(|c| c.name().as_slice() == b"I18n");
    if !of_i18n || !matches!(call.name().as_slice(), b"t" | b"translate") || call.block().is_some() {
        return None;
    }
    let args: Vec<Node<'_>> = call.arguments()?.arguments().iter().collect();
    let [key] = args.as_slice() else { return None };
    string_value(key).or_else(|| symbol_value(key))
}

fn push_message(
    value: &Node<'_>,
    kind: &str,
    counted: bool,
    class_consts: &super::ClassConsts,
    built: &mut BuiltRule,
) {
    let BuiltRule { message: slot, message_key: key_slot, message_translation: translation, message_gaps: gaps, .. } = built;
    *translation = translated_message(value);
    if translation.is_some() {
        *slot = None;
        *key_slot = None;
        return;
    }
    if let Some(sym) = symbol_value(value) {
        *key_slot = Some(Symbol::from(sym.as_str()));
        *slot = None;
        return;
    }
    let Some(text) = class_consts.string_expr(value) else {
        gaps.push(format!("{kind}: message"));
        return;
    };
    // The placeholders as I18n reads the String: `%%` is a literal `%`
    // (`%%{x}` names nothing), a `%<name>` format reference is refused,
    // and a `%<` without a name and `>` (`"must be %< 10"`) is text.
    let allowed = |name: &str| matches!(name, "value" | "attribute" | "model") || (counted && name == "count");
    let known = crate::i18n::pieces(&text)
        .is_ok_and(|pieces| pieces.iter().all(|p| !matches!(p, crate::i18n::Piece::Name(n) if !allowed(n))));
    if !known {
        gaps.push(format!("{kind}: message"));
        return;
    }
    *slot = Some(text);
    *key_slot = None;
}

/// `if:` / `unless:` — the same reader a callback uses. A Symbol is the
/// predicate called on the record; a zero-arity lambda/proc contributes
/// its body. A later value for the same key replaces the earlier one,
/// matching Ruby's last-duplicate-key-wins rule. Anything the reader
/// rejects (an arity>0 lambda, a String, an unsupported array, a
/// captured local, a body survey mode had to stub with `nil`) stays a
/// reported gap.
fn push_condition(
    value: &Node<'_>,
    file: &str,
    cond_slot: &mut Option<Expr>,
    option: &str,
    gaps: &mut Vec<String>,
) {
    // Survey mode turns an unsupported expression into `nil` and still
    // returns it. A guard built from that placeholder skips or runs
    // checks Rails would not. The expression error stays on the survey
    // ledger; the validates call is the reported gap.
    let before = super::super::survey::recorded().len();
    if let Some(cond) = super::condition_option(option, value, file)
        && super::super::survey::recorded().len() == before
    {
        *cond_slot = Some(cond);
        return;
    }
    gaps.push(option.to_string());
}

/// `on:` as a guard on the record. Rails runs a validation in the context
/// `valid?` / `save` use: `:create` for a new record, `:update` for a
/// persisted one, and custom contexts when `validation_context` matches.
/// When `validation_context` is `nil` (default `valid?` / `save`), `:create`
/// checks `!self.persisted?` and `:update` checks `self.persisted?`.
///
/// `self.persisted?` rather than a bare `new_record?`: `persisted?` is
/// synthesized per model on every target, while `new_record?` lives on
/// the runtime Base, which a rust or go struct does not inherit (the same
/// spelling `model_to_library::markers` uses, for the same reason).
/// `!self.<attr>.nil?`, the guard a call-level `allow_nil:` puts on a rule
/// that stores no flag (presence).
/// `!self.<attr>.blank?`: Rails' `allow_blank:` skips nil, `""` and `"  "`.
fn not_blank(attr: &Symbol) -> Expr {
    let read = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
            method: attr.clone(),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    );
    let blank = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(read), method: Symbol::from("blank?"), args: Vec::new(), block: None, parenthesized: false },
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(blank), method: Symbol::from("!"), args: Vec::new(), block: None, parenthesized: false },
    )
}

fn not_nil(attr: &Symbol) -> Expr {
    let read = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
            method: attr.clone(),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    );
    let nil = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(read), method: Symbol::from("nil?"), args: Vec::new(), block: None, parenthesized: false },
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: Some(nil), method: Symbol::from("!"), args: Vec::new(), block: None, parenthesized: false },
    )
}

pub(super) fn context_guard(value: &Node<'_>) -> Option<Option<Expr>> {
    let mut contexts: Vec<String> = Vec::new();
    if let Some(array) = value.as_array_node() {
        for element in array.elements().iter() {
            let ctx = symbol_value(&element)?;
            if !contexts.contains(&ctx) {
                contexts.push(ctx);
            }
        }
    } else {
        contexts.push(symbol_value(value)?);
    }
    if contexts.is_empty() {
        return None;
    }
    let read_ctx = || {
        let mut read = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                method: Symbol::from("validation_context"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        // Not left for the analyzer: untyped, Rust compares the getter's `Option` with a bare string, which does not compile.
        read.ty = Some(Ty::Union { variants: vec![Ty::Sym, Ty::Nil].into() });
        read
    };
    let ctx_nil = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(read_ctx()),
                method: Symbol::from("nil?"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        )
    };
    let ctx_eq = |ctx: &str| {
        let sym = Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Sym { value: Symbol::from(ctx) } },
        );
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(read_ctx()),
                method: Symbol::from("=="),
                args: vec![sym],
                block: None,
                parenthesized: false,
            },
        )
    };
    let persisted = || {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                method: Symbol::from("persisted?"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        )
    };
    let bool_or = |left: Expr, right: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left,
                right,
            },
        )
    };
    let bool_and = |left: Expr, right: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::And,
                surface: crate::expr::BoolOpSurface::Symbol,
                left,
                right,
            },
        )
    };
    let has_create = contexts.iter().any(|c| c == "create");
    let has_update = contexts.iter().any(|c| c == "update");
    // On strict targets without a runtime validation context, `validation_context` is `nil`,
    // so `:create`/`:update` fall back to `!self.persisted?` / `self.persisted?`. When an
    // explicit context is active (Ruby/JRuby `valid?(:custom)` or `save(context: :custom)`),
    // only contexts matching `validation_context` run, matching Rails.
    let mut parts: Vec<Expr> = Vec::new();
    if has_create && has_update {
        parts.push(bool_or(bool_or(ctx_nil(), ctx_eq("create")), ctx_eq("update")));
    } else if has_create {
        let not_persisted = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(persisted()),
                method: Symbol::from("!"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        parts.push(bool_or(bool_and(ctx_nil(), not_persisted), ctx_eq("create")));
    } else if has_update {
        parts.push(bool_or(bool_and(ctx_nil(), persisted()), ctx_eq("update")));
    }
    for ctx in &contexts {
        if ctx != "create" && ctx != "update" {
            parts.push(ctx_eq(ctx));
        }
    }
    let mut guard: Option<Expr> = None;
    for part in parts {
        guard = Some(match guard {
            None => part,
            Some(prev) => bool_or(prev, part),
        });
    }
    Some(guard)
}

/// Both guards hold (`on:`'s context guard and an `if:` condition), or
/// whichever one is present.
pub(super) fn and_guard(a: Option<Expr>, b: Option<Expr>) -> Option<Expr> {
    match (a, b) {
        (Some(a), Some(b)) => Some(Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp { op: BoolOpKind::And, surface: BoolOpSurface::Symbol, left: a, right: b },
        )),
        (a, b) => a.or(b),
    }
}

/// `uniqueness: true` or `{ scope:, case_sensitive:, allow_nil:,
/// allow_blank:, conditions:, if:, unless:, message: }`. A model with a
/// `default_scope` lowers too: the check queries `Model.unscoped`, as
/// Rails' UniquenessValidator does.
fn parse_uniqueness(value: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    use crate::dialect::ValidationRule;
    let rule = |scope, case_sensitive, allow_nil, allow_blank, conditions| ValidationRule::Uniqueness {
        scope,
        case_sensitive,
        allow_nil,
        allow_blank,
        conditions,
    };
    match super::super::util::bool_value(value) {
        Some(true) => return RuleParse::Rule(BuiltRule::bare(rule(Vec::new(), true, false, false, None))),
        Some(false) => return RuleParse::Skip,
        None => {}
    }
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec!["uniqueness".to_string()]);
    };
    let mut scope: Vec<Symbol> = Vec::new();
    let mut case_sensitive = true;
    let mut allow_nil = false;
    let mut allow_blank = false;
    let mut conditions = None;
    let mut built = BuiltRule::bare(rule(Vec::new(), true, false, false, None));
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push("uniqueness".to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push("uniqueness".to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            "prepend" => {} // Read once by parse_validator.
            "scope" => {
                let names: Option<Vec<Symbol>> = if let Some(array) = child.as_array_node() {
                    array.elements().iter().map(|e| symbol_value(&e).map(|s| Symbol::from(s.as_str()))).collect()
                } else {
                    symbol_value(&child).map(|s| vec![Symbol::from(s.as_str())])
                };
                match names {
                    Some(names) => scope = names,
                    None => gaps.push("uniqueness: scope".to_string()),
                }
            }
            "case_sensitive" => match super::super::util::bool_value(&child) {
                Some(flag) => case_sensitive = flag,
                None => gaps.push("uniqueness: case_sensitive".to_string()),
            },
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(flag) => {
                    allow_nil = flag;
                    built.own_allow_nil = true;
                }
                None => gaps.push("uniqueness: allow_nil".to_string()),
            },
            "allow_blank" => match super::super::util::bool_value(&child) {
                Some(flag) => {
                    allow_blank = flag;
                    built.own_allow_blank = true;
                }
                None => gaps.push("uniqueness: allow_blank".to_string()),
            },
            "conditions" => match parse_uniqueness_conditions(&child, file) {
                Some(cond) => conditions = Some(cond),
                None => gaps.push("uniqueness: conditions".to_string()),
            },
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps),
            "message" => push_message(&child, "uniqueness", false, class_consts, &mut built),
            other => gaps.push(format!("uniqueness: {other}")),
        }
    }
    if !gaps.is_empty() {
        return built.gap(gaps);
    }
    built.rule = rule(scope, case_sensitive, allow_nil, allow_blank, conditions);
    RuleParse::Rule(built)
}

/// `uniqueness: { conditions: -> { … } }` / `->(record) { … }` (or `lambda` /
/// `proc`). Evaluated via `relation.instance_exec(&conditions)` in Rails
/// (passing the validated record when arity is 1). Rejects bodies that read
/// relation ivars or jump out of the lambda (`return`/`next`/`break`) so
/// inline lowering stays equivalent.
fn parse_uniqueness_conditions(
    node: &Node<'_>,
    file: &str,
) -> Option<crate::dialect::UniquenessConditions> {
    use crate::expr::{Expr, ExprNode, LValue};
    let before = super::super::survey::recorded().len();
    let expr = super::super::expr::ingest_expr(node, file).ok()?;
    if super::super::survey::recorded().len() != before {
        return None;
    }
    let lambda = match &*expr.node {
        ExprNode::Lambda { .. } => expr,
        ExprNode::Send { recv: None, method, args, block: Some(block), .. }
            if args.is_empty()
                && matches!(method.as_str(), "lambda" | "proc")
                && matches!(&*block.node, ExprNode::Lambda { .. }) =>
        {
            block.clone()
        }
        _ => return None,
    };
    let ExprNode::Lambda {
        params,
        rest_param: None,
        extra_params,
        block_param: None,
        body,
        ..
    } = &*lambda.node
    else {
        return None;
    };
    if !extra_params.is_empty() || params.len() > 1 || numbered_parameters(node).is_some_and(|n| n > 0) {
        return None;
    }
    fn unmovable_lvalue(lv: &LValue) -> bool {
        match lv {
            LValue::Ivar { .. } => true,
            LValue::Attr { recv, .. } => unmovable(recv),
            LValue::Index { recv, index } => unmovable(recv) || unmovable(index),
            LValue::Var { .. } | LValue::Const { .. } => false,
        }
    }
    fn unmovable(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Ivar { .. }
            | ExprNode::Return { .. }
            | ExprNode::Next { .. }
            | ExprNode::Break { .. } => return true,
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
                if unmovable_lvalue(target) {
                    return true;
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                if targets.iter().any(unmovable_lvalue) {
                    return true;
                }
            }
            ExprNode::Defined { operand } => return unmovable(operand),
            _ => {}
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || unmovable(c));
        found
    }
    if unmovable(body) {
        return None;
    }
    Some(crate::dialect::UniquenessConditions {
        param: params.first().cloned(),
        body: body.clone(),
    })
}

/// `allow_blank: true` skips every validator when the value is blank.
/// Presence is then a dead check (Rails runs validations before
/// `before_save`, which is what lobsters' `allow_blank: true, presence:
/// true` session token relies on). A max-only length passes on blank,
/// and absence wants blank. Anything else needs a skip-when-blank guard
/// this build does not lower.
fn blank_safe(rule: &crate::dialect::ValidationRule) -> bool {
    use crate::dialect::ValidationRule;
    match rule {
        // A blank value passes absence, and presence under `allow_blank:` is
        // dropped. A maximum-only length is not safe: `"  "` is blank and
        // two characters long, so `maximum: 1` would reject what Rails skips.
        ValidationRule::Presence | ValidationRule::Absence => true,
        _ => false,
    }
}

/// The detail of a message option a kept rule runs without.
const MESSAGE_GAP: &str =
    "message option not lowered; the rule runs with its default message, so it accepts and rejects the records Rails does, but the error text differs";

/// `` `presence:`, `length:` ``.
fn rule_list(keys: &[String]) -> String {
    keys.iter().map(|key| format!("`{key}:`")).collect::<Vec<_>>().join(", ")
}

/// What a dropped rule's warning adds when the call keeps other rules
/// (`kept`, by key): nothing when it keeps none, the rule being the call.
pub(in crate::ingest) fn dropped_rule_note(rule: &str, kept: &[String]) -> String {
    if kept.is_empty() {
        String::new()
    } else {
        format!("; only the `{rule}:` rule is dropped, the call keeps {}", rule_list(kept))
    }
}

/// One warning per attribute and option: `detail`, or the condition or
/// option one the option names, then `note`.
fn record_validation_gaps(
    file: &str,
    span: Span,
    method: &str,
    attrs: &[Symbol],
    options: &[String],
    detail: Option<&str>,
    note: &str,
) {
    let targets: Vec<(String, String)> = if attrs.is_empty() {
        options
            .iter()
            .map(|option| (format!("{method} {option}:"), option.clone()))
            .collect()
    } else {
        attrs
            .iter()
            .flat_map(|attr| {
                options
                    .iter()
                    .map(move |option| (format!("{method} :{attr}, {option}:"), option.clone()))
            })
            .collect()
    };
    for (construct, option) in targets {
        let detail = if let Some(detail) = detail {
            detail
        } else if matches!(
            option.as_str(),
            "if" | "unless" | "on" | "allow_nil" | "allow_blank"
        ) || option.ends_with(": if")
            || option.ends_with(": unless")
        {
            "condition not lowered; emitting the check would reject records Rails accepts"
        } else {
            "validation option not lowered; Rails rejects records this build saves"
        };
        let mut diagnostic =
            crate::diagnostic::Diagnostic::unsupported(span, None, construct, format!("{detail}{note}"));
        diagnostic.severity = crate::diagnostic::Severity::Warning;
        let message = diagnostic.message.clone();
        super::super::prism::push(diagnostic);
        super::super::survey::record(&IngestError::Unsupported {
            file: file.into(),
            message,
        });
    }
}

fn hash_elements<'a>(node: &Node<'a>) -> Option<ruby_prism::NodeList<'a>> {
    if let Some(hash) = node.as_hash_node() {
        return Some(hash.elements());
    }
    node.as_keyword_hash_node().map(|hash| hash.elements())
}

fn parse_of_options<'a>(
    kind: ValidatesKind,
    elements: &ruby_prism::NodeList<'a>,
    file: &str,
    allow_blank: &mut bool,
    allow_nil: &mut Option<bool>,
    call_if_cond: &mut Option<Expr>,
    call_unless_cond: &mut Option<Expr>,
    on_guard: &mut Option<Expr>,
    drafts: &mut Vec<BuiltRule>,
    gaps: &mut Vec<String>,
    class_consts: &super::ClassConsts,
) {
    use crate::dialect::ValidationRule;
    let mut only_integer = false;
    let mut bounds = NumericBounds::default();
    let mut inclusion: Option<InclusionSpec> = None;
    let mut with_pattern: Option<(String, String)> = None;
    let mut without_pattern: Option<(String, String)> = None;
    let mut saw_rule_key = false;
    let mut prepend = false;
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push("options".to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push("options".to_string());
            continue;
        };
        let value = assoc.value();
        match key.as_str() {
            "prepend" => match class_consts.truthiness(&value) {
                Some(flag) => prepend = flag,
                None => gaps.push("prepend".to_string()),
            },
            "allow_blank" => match super::super::util::bool_value(&value) {
                Some(true) => *allow_blank = true,
                Some(false) => {}
                None => gaps.push("allow_blank".to_string()),
            },
            "allow_nil" => match super::super::util::bool_value(&value) {
                Some(flag) => *allow_nil = Some(flag),
                None => gaps.push("allow_nil".to_string()),
            },
            "if" => push_condition(&value, file, call_if_cond, "if", gaps),
            "unless" => push_condition(&value, file, call_unless_cond, "unless", gaps),
            "on" => match context_guard(&value) {
                Some(guard) => *on_guard = guard,
                None => gaps.push(key),
            },
            "strict" | "message" => gaps.push(key),
            "only_integer" if matches!(kind, ValidatesKind::Numericality) => {
                saw_rule_key = true;
                match super::super::util::bool_value(&value) {
                    Some(flag) => only_integer = flag,
                    None => gaps.push("numericality: only_integer".to_string()),
                }
            }
            option if matches!(kind, ValidatesKind::Numericality) && NUMERIC_BOUNDS.contains(&option) => {
                saw_rule_key = true;
                if !bounds.read(option, &value, file, class_consts) {
                    gaps.push(format!("numericality: {option}"));
                }
            }
            "in" | "within" if matches!(kind, ValidatesKind::Inclusion | ValidatesKind::Exclusion) => {
                saw_rule_key = true;
                match inclusion_values(&value, class_consts) {
                    Some(spec) => inclusion = Some(spec),
                    None => gaps.push(format!("{}: in", set_label(&kind))),
                }
            }
            "with" if matches!(kind, ValidatesKind::Format) => {
                saw_rule_key = true;
                match resolve_format_regex(&value, class_consts) {
                    Some(resolved) => with_pattern = Some(resolved),
                    None => gaps.push("format: with".to_string()),
                }
            }
            "without" if matches!(kind, ValidatesKind::Format) => {
                saw_rule_key = true;
                match resolve_format_regex(&value, class_consts) {
                    Some(resolved) => without_pattern = Some(resolved),
                    None => gaps.push("format: without".to_string()),
                }
            }
            other => {
                let prefix = match kind {
                    ValidatesKind::Numericality => "numericality",
                    ValidatesKind::Inclusion => "inclusion",
                    ValidatesKind::Exclusion => "exclusion",
                    ValidatesKind::Format => "format",
                    ValidatesKind::Map => "validates",
                };
                gaps.push(format!("{prefix}: {other}"));
            }
        }
    }
    if !gaps.is_empty() {
        return;
    }
    let rule = match kind {
        ValidatesKind::Numericality => bounds.rule(only_integer, None, None, None),
        ValidatesKind::Inclusion | ValidatesKind::Exclusion => match inclusion {
            Some(spec) => set_rule(spec, matches!(kind, ValidatesKind::Exclusion)),
            None if !saw_rule_key => {
                gaps.push(set_label(&kind).to_string());
                return;
            }
            None => {
                gaps.push(format!("{}: in", set_label(&kind)));
                return;
            }
        },
        ValidatesKind::Format => match (with_pattern, without_pattern) {
            (Some((pattern, flags)), None) => ValidationRule::Format {
                pattern,
                flags,
                without: false,
                allow_nil: None,
                allow_blank: None,
            },
            (None, Some((pattern, flags))) => ValidationRule::Format {
                pattern,
                flags,
                without: true,
                allow_nil: None,
                allow_blank: None,
            },
            (Some(_), Some(_)) => {
                gaps.push("format: without".to_string());
                return;
            }
            (None, None) => {
                gaps.push("format: with".to_string());
                return;
            }
        },
        ValidatesKind::Map => return,
    };
    let mut built = BuiltRule::bare(rule);
    built.prepend = prepend;
    drafts.push(built);
}

fn parse_validator(key: &str, value: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    use crate::dialect::ValidationRule;
    let mut parsed = match key {
        "presence" => parse_bool_or_hash(value, ValidationRule::Presence, "presence", file, class_consts),
        "absence" => parse_bool_or_hash(value, ValidationRule::Absence, "absence", file, class_consts),
        "confirmation" => parse_confirmation(value, file, class_consts),
        "acceptance" => parse_acceptance(value, file, class_consts),
        "length" => parse_length_rule(value, file, class_consts),
        "numericality" => parse_numericality(value, file, class_consts),
        "inclusion" => parse_set(value, file, false, class_consts),
        "exclusion" => parse_set(value, file, true, class_consts),
        "uniqueness" => parse_uniqueness(value, file, class_consts),
        "format" => parse_format(value, file, class_consts),
        "comparison" => parse_comparison(value, file, class_consts),
        other => RuleParse::Gap(vec![other.to_string()]),
    };
    // Scheduling is shared by every validator, independently of its own options.
    if let (RuleParse::Rule(built), Some(elements)) = (&mut parsed, hash_elements(value)) {
        for el in elements.iter() {
            let Some(assoc) = el.as_assoc_node() else { continue };
            if symbol_value(&assoc.key()).as_deref() == Some("prepend") {
                match class_consts.truthiness(&assoc.value()) {
                    Some(flag) => built.prepend = flag,
                    None => return RuleParse::Gap(vec![format!("{key}: prepend")]),
                }
            }
        }
    }
    parsed
}

/// `acceptance: true`, `acceptance: false`, or `acceptance: { accept:,
/// allow_nil:, … }`. Rails' `AcceptanceValidator` merges the options over
/// `{ allow_nil: true, accept: ["1", true] }`, so an unset `accept:` is that
/// default and an unset `allow_nil:` stays `None` (read as `true`). An
/// `accept:` value is a literal String, Integer or Boolean, or an Array of
/// them; anything else stays the gap.
fn parse_acceptance(value: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    use crate::dialect::ValidationRule;
    let default_accept = || vec![Literal::Str { value: "1".to_string() }, Literal::Bool { value: true }];
    match super::super::util::bool_value(value) {
        Some(true) => {
            return RuleParse::Rule(BuiltRule::bare(ValidationRule::Acceptance { accept: default_accept(), allow_nil: None }))
        }
        Some(false) => return RuleParse::Skip,
        None => {}
    }
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec!["acceptance".to_string()]);
    };
    let mut accept = None;
    let mut allow_nil = None;
    let mut built = BuiltRule::bare(ValidationRule::Acceptance { accept: Vec::new(), allow_nil: None });
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push("acceptance".to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push("acceptance".to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            "prepend" => {} // Read once by parse_validator.
            "accept" => match acceptance_values(&child) {
                Some(values) => accept = Some(values),
                None => gaps.push("acceptance: accept".to_string()),
            },
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(flag) => {
                    allow_nil = Some(flag);
                    built.own_allow_nil = true;
                }
                None => gaps.push("allow_nil".to_string()),
            },
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps),
            "message" => push_message(&child, "acceptance", false, class_consts, &mut built),
            other => gaps.push(format!("acceptance: {other}")),
        }
    }
    if !gaps.is_empty() {
        return built.gap(gaps);
    }
    built.rule = ValidationRule::Acceptance { accept: accept.unwrap_or_else(default_accept), allow_nil };
    RuleParse::Rule(built)
}

/// `accept: true`, `accept: "yes"` or `accept: [true, "true", "1"]`
/// (Rails reads it through `Array(...)`).
fn acceptance_values(node: &Node<'_>) -> Option<Vec<Literal>> {
    let atom = |node: &Node<'_>| {
        literal_atom(node).filter(|lit| matches!(lit, Literal::Str { .. } | Literal::Int { .. } | Literal::Bool { .. }))
    };
    match node.as_array_node() {
        Some(array) => array.elements().iter().map(|element| atom(&element)).collect(),
        None => atom(node).map(|lit| vec![lit]),
    }
}

/// `presence: true`, `presence: false`, or `presence: { if: :live? }`.
fn parse_confirmation(value: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    let mut case_sensitive = None;
    for el in hash_elements(value).iter().flat_map(|e| e.iter()) {
        let Some(assoc) = el.as_assoc_node() else { continue };
        if symbol_value(&assoc.key()).as_deref() == Some("case_sensitive") {
            match super::super::util::bool_value(&assoc.value()) {
                Some(b) => case_sensitive = Some(b),
                None => return RuleParse::Gap(vec!["confirmation: case_sensitive".to_string()]),
            }
        }
    }
    parse_bool_or_hash(
        value,
        crate::dialect::ValidationRule::Confirmation { case_sensitive },
        "confirmation",
        file,
        class_consts,
    )
}

fn parse_bool_or_hash(
    value: &Node<'_>,
    rule: crate::dialect::ValidationRule,
    name: &str,
    file: &str,
    class_consts: &super::ClassConsts,
) -> RuleParse {
    match super::super::util::bool_value(value) {
        Some(true) => return RuleParse::Rule(BuiltRule::bare(rule)),
        Some(false) => return RuleParse::Skip,
        None => {}
    }
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec![name.to_string()]);
    };
    let mut built = BuiltRule::bare(rule);
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push(name.to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push(name.to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            "prepend" => {} // Read once by parse_validator.
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => {
                push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps)
            }
            // `allow_nil: false` is Rails' default, but stated in the
            // rule's own hash it wins over a call-level `allow_nil: true`.
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(false) => built.own_allow_nil = true,
                _ => gaps.push("allow_nil".to_string()),
            },
            "message" => push_message(&child, name, false, class_consts, &mut built),
            "allow_blank" | "strict" | "except_on" => gaps.push(format!("{name}: {key}")),
            // Not a gap: Rails' presence and absence validators read no other key (lobsters' `presence: { with: true }`)
            _ => {}
        }
    }
    if gaps.is_empty() {
        RuleParse::Rule(built)
    } else {
        built.gap(gaps)
    }
}

/// Every key Rails 8.1.4's `NumericalityValidator` reads: its
/// `RESERVED_OPTIONS` (the compare checks, `odd` / `even`, `in`,
/// `only_integer`, `only_numeric`), the options every validator takes,
/// and the ones Rails consumes before the validator runs: scheduling's
/// `VALID_OPTIONS_FOR_VALIDATE` (`except_on`, `prepend`) and
/// `EachValidator`'s `attributes`, which a rule's own hash overrides the
/// validated fields with. Any other key is an interpolation option for
/// the error message, which the default messages never name, so Rails
/// ignores it.
const NUMERICALITY_OPTIONS: &[&str] = &[
    "greater_than",
    "greater_than_or_equal_to",
    "equal_to",
    "less_than",
    "less_than_or_equal_to",
    "other_than",
    "odd",
    "even",
    "in",
    "only_integer",
    "only_numeric",
    "allow_nil",
    "allow_blank",
    "message",
    "if",
    "unless",
    "on",
    "strict",
    "except_on",
    "prepend",
    "attributes",
];

/// A key the validator does not read: Rails ignores it, and so does the
/// lowering, with a note naming the key (and the option it most likely
/// meant: `greater_than_or_equal` for `greater_than_or_equal_to`).
fn ignored_validator_option(validator: &str, option: &str, known: &[&str], assoc: &ruby_prism::AssocNode<'_>, file: &str) {
    let hint = known.iter().find(|k| k.strip_suffix("_to") == Some(option)).map(|k| Symbol::from(*k));
    let kind = crate::diagnostic::DiagnosticKind::IgnoredValidatorOption {
        validator: Symbol::from(validator),
        option: Symbol::from(option),
        hint,
    };
    let location = assoc.location();
    let span = Span {
        file: super::super::sources::file_id(file),
        start: location.start_offset() as u32,
        end: location.end_offset() as u32,
    };
    super::super::prism::push(crate::diagnostic::Diagnostic {
        span,
        severity: crate::diagnostic::Diagnostic::default_severity(&kind),
        message: crate::diagnostic::Diagnostic::stub_text(&kind),
        kind,
    });
}

/// Rails' `COMPARE_CHECKS`, in the order both validators run them.
pub(crate) const NUMERIC_BOUNDS: [&str; 6] =
    ["greater_than", "greater_than_or_equal_to", "equal_to", "less_than", "less_than_or_equal_to", "other_than"];

/// A bound Rails' `resolve_value` asks for as it validates: a Symbol's method or a lambda's body.
fn read_bound(node: &Node<'_>, file: &str) -> Option<Expr> {
    if let Some(body) = class_side_lambda_body(node, file) {
        return Some(body);
    }
    match inclusion_call(node, file, None) {
        Some(InclusionSpec::Call(bound)) => Some(bound),
        _ => None,
    }
}

/// A numericality rule's bounds as they are read, the last of a repeated option winning, as a Ruby Hash keeps it.
#[derive(Default)]
struct NumericBounds {
    fixed: [Option<f64>; 6],
    read: Vec<(Symbol, Expr)>,
}

impl NumericBounds {
    /// Whether `option`'s value is a bound this build lowers.
    fn read(&mut self, option: &str, node: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> bool {
        let Some(slot) = NUMERIC_BOUNDS.iter().position(|o| *o == option) else { return false };
        // Not `bound_value`: the message prints a whole Float or a BigDecimal with its `.0`, and an `f64` slot prints the Integer.
        let float = printed_float(node).map(|value| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Float { value } }));
        let fixed = if float.is_some() { None } else { bound_value(node, class_consts) };
        let read = if fixed.is_some() { None } else { float.or_else(|| read_bound(node, file)) };
        let (fixed, read) = match read.as_ref().map(|bound| &*bound.node) {
            Some(ExprNode::Lit { value: Literal::Int { value } }) if (*value as f64) as i128 == i128::from(*value) => (Some(*value as f64), None),
            _ => (fixed, read),
        };
        self.read.retain(|(o, _)| o.as_str() != option);
        self.fixed[slot] = fixed;
        let known = fixed.is_some() || read.is_some();
        self.read.extend(read.map(|bound| (Symbol::from(option), bound)));
        known
    }

    fn rule(
        self,
        only_integer: bool,
        allow_nil: Option<bool>,
        allow_blank: Option<bool>,
        in_range: Option<crate::dialect::InclusionRange>,
    ) -> crate::dialect::ValidationRule {
        let [gt, gte, eq, lt, lte, other_than] = self.fixed;
        crate::dialect::ValidationRule::Numericality {
            only_integer,
            gt,
            lt,
            gte,
            lte,
            eq,
            other_than,
            allow_nil,
            allow_blank,
            in_range,
            read_bounds: self.read,
        }
    }
}

/// `5.0`, or a `BigDecimal("1.5")` an `f64` holds: the Float a target compares and prints.
fn printed_float(node: &Node<'_>) -> Option<f64> {
    if let Some(float) = node.as_float_node() {
        return Some(float.value()).filter(|n| *n == n.trunc());
    }
    let call = node.as_call_node()?;
    if call.receiver().is_some() || call.name().as_slice() != b"BigDecimal" {
        return None;
    }
    let args = call.arguments()?;
    let mut args = args.arguments().iter();
    let text = string_value(&args.next()?)?;
    // Not past 15 significant digits: the Float would be another number.
    let digits = text.chars().filter(char::is_ascii_digit).count();
    if args.next().is_some() || digits == 0 || digits > 15 || !text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')) {
        return None;
    }
    text.parse().ok()
}

fn parse_numericality(value: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    if super::super::util::bool_value(value) == Some(true) {
        return RuleParse::Rule(BuiltRule::bare(NumericBounds::default().rule(false, None, None, None)));
    }
    if super::super::util::bool_value(value) == Some(false) {
        return RuleParse::Skip;
    }
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec!["numericality".to_string()]);
    };
    let mut only_integer = false;
    let mut bounds = NumericBounds::default();
    let mut allow_nil = None;
    let mut allow_blank = None;
    let mut in_range = None;
    let mut built = BuiltRule::bare(NumericBounds::default().rule(false, None, None, None));
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push("numericality".to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push("numericality".to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            "prepend" => {} // Read once by parse_validator.
            "only_integer" => match super::super::util::bool_value(&child) {
                Some(flag) => only_integer = flag,
                None => gaps.push("numericality: only_integer".to_string()),
            },
            option if NUMERIC_BOUNDS.contains(&option) => {
                if !bounds.read(option, &child, file, class_consts) {
                    gaps.push(format!("numericality: {option}"));
                }
            }
            "in" => match bound_range(&child, class_consts) {
                Some(range) => in_range = Some(range),
                None => gaps.push("numericality: in".to_string()),
            },
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => {
                push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps)
            }
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(flag) => allow_nil = Some(flag),
                None => gaps.push("allow_nil".to_string()),
            },
            "allow_blank" => match super::super::util::bool_value(&child) {
                Some(flag) => allow_blank = Some(flag),
                None => gaps.push("allow_blank".to_string()),
            },
            "message" => push_message(&child, "numericality", false, class_consts, &mut built),
            other if NUMERICALITY_OPTIONS.contains(&other) => gaps.push(format!("numericality: {other}")),
            other => ignored_validator_option("numericality", other, NUMERICALITY_OPTIONS, &assoc, file),
        }
    }
    if !gaps.is_empty() {
        return built.gap(gaps);
    }
    built.rule = bounds.rule(only_integer, allow_nil, allow_blank, in_range);
    RuleParse::Rule(built)
}

/// `inclusion:` or, with `exclusion`, `exclusion:` — the same `in:` /
/// `within:` shapes, as a membership or a non-membership rule.
fn parse_set(value: &Node<'_>, file: &str, exclusion: bool, class_consts: &super::ClassConsts) -> RuleParse {
    let label = if exclusion { "exclusion" } else { "inclusion" };
    // `exclusion: false` / `inclusion: false` — Rails' `validates` skips
    // a validator whose options are false, keeping the call's other rules.
    if super::super::util::bool_value(value) == Some(false) {
        return RuleParse::Skip;
    }
    if let Some(spec) = inclusion_values(value, class_consts) {
        return RuleParse::Rule(BuiltRule::bare(set_rule(spec, exclusion)));
    }
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec![label.to_string()]);
    };
    let mut values = None;
    let mut built = BuiltRule::bare(set_rule(InclusionSpec::List(Vec::new()), exclusion));
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push(label.to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push(label.to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            "prepend" => {} // Read once by parse_validator.
            "in" | "within" => match inclusion_values(&child, class_consts)
                .or_else(|| inclusion_call(&child, file, Some(class_consts)))
            {
                Some(spec) => values = Some(spec),
                None => gaps.push(format!("{label}: in")),
            },
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => {
                push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps)
            }
            // The rule's own option wins over the call's, as Rails merges
            // the call's options under each validator's own.
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(flag) => {
                    built.nil_skip = flag;
                    built.own_allow_nil = true;
                }
                None => gaps.push("allow_nil".to_string()),
            },
            "allow_blank" => match super::super::util::bool_value(&child) {
                Some(flag) => {
                    built.blank_skip = flag;
                    built.own_allow_blank = true;
                }
                None => gaps.push("allow_blank".to_string()),
            },
            "message" => push_message(&child, label, false, class_consts, &mut built),
            other => gaps.push(format!("{label}: {other}")),
        }
    }
    if !gaps.is_empty() {
        return built.gap(gaps);
    }
    match values {
        Some(spec) => {
            built.rule = set_rule(spec, exclusion);
            RuleParse::Rule(built)
        }
        None => built.gap(vec![format!("{label}: in")]),
    }
}

/// `comparison:` — Rails' `ComparisonValidator` options, each bound a literal, a Symbol (the record's method) or a
/// lambda (`-> { min_supported_date }`, its body run on the record), with the guards and flags `inclusion:` takes.
fn parse_comparison(value: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    use crate::dialect::ValidationRule;
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec!["comparison".to_string()]);
    };
    let mut checks: Vec<(Symbol, crate::expr::Expr)> = Vec::new();
    let mut built = BuiltRule::bare(ValidationRule::Comparison { checks: Vec::new() });
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push("comparison".to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push("comparison".to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            option if NUMERIC_BOUNDS.contains(&option) => {
                let bound = read_bound(&child, file).or_else(|| {
                    super::super::expr::ingest_expr(&child, file).ok().filter(|e| matches!(&*e.node, crate::expr::ExprNode::Lit { .. }))
                });
                // Not a constant's Symbol, which Rails calls on the record.
                let bound = bound.or_else(|| {
                    let value = class_consts.atom(&child)?;
                    matches!(value, Literal::Int { .. } | Literal::Float { .. } | Literal::Str { .. })
                        .then(|| crate::expr::Expr::new(crate::span::Span::synthetic(), crate::expr::ExprNode::Lit { value }))
                });
                // A repeated option is the last one written, as a Ruby Hash keeps it.
                match bound {
                    Some(bound) => {
                        checks.retain(|(option, _)| option.as_str() != key.as_str());
                        checks.push((Symbol::from(key.as_str()), bound));
                    }
                    None => gaps.push(format!("comparison: {key}")),
                }
            }
            "prepend" => {}
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps),
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(flag) => {
                    built.nil_skip = flag;
                    built.own_allow_nil = true;
                }
                None => gaps.push("allow_nil".to_string()),
            },
            "allow_blank" => match super::super::util::bool_value(&child) {
                Some(flag) => {
                    built.blank_skip = flag;
                    built.own_allow_blank = true;
                }
                None => gaps.push("allow_blank".to_string()),
            },
            "message" => push_message(&child, "comparison", false, class_consts, &mut built),
            other => gaps.push(format!("comparison: {other}")),
        }
    }
    if checks.is_empty() {
        gaps.push("comparison".to_string());
    }
    if !gaps.is_empty() {
        return built.gap(gaps);
    }
    // Rails checks in its own order (`options.slice(*COMPARE_CHECKS.keys)`), not the order written.
    checks.sort_by_key(|(option, _)| NUMERIC_BOUNDS.iter().position(|o| *o == option.as_str()));
    built.rule = ValidationRule::Comparison { checks };
    RuleParse::Rule(built)
}

/// Rails' `resolve_value`: a lambda of no parameters is called as it is, so its body runs on the class it was written
/// in (maybe's `-> { min_supported_date }`, a class method). Read from the record that validates: what the body calls
/// without a receiver, and `self`, are `self.class`.
fn class_side_lambda_body(node: &Node<'_>, file: &str) -> Option<crate::expr::Expr> {
    use crate::expr::{Expr, ExprNode};
    fn to_class(e: &mut Expr) {
        e.node.for_each_child_mut(&mut |c| to_class(c));
        let class_of_self = |span| {
            Expr::new(span, ExprNode::Send { recv: Some(Expr::new(span, ExprNode::SelfRef)), method: Symbol::from("class"), args: vec![], block: None, parenthesized: false })
        };
        match &mut *e.node {
            ExprNode::SelfRef => *e = class_of_self(e.span),
            ExprNode::Send { recv: recv @ None, .. } => *recv = Some(class_of_self(e.span)),
            _ => {}
        }
    }
    let expr = super::super::expr::ingest_expr(node, file).ok()?;
    let lambda = match &*expr.node {
        ExprNode::Lambda { .. } => expr,
        ExprNode::Send { recv: None, method, args, block: Some(block), .. }
            if args.is_empty() && matches!(method.as_str(), "lambda" | "proc") && matches!(&*block.node, ExprNode::Lambda { .. }) =>
        {
            block.clone()
        }
        _ => return None,
    };
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*lambda.node else { return None };
    if !params.is_empty() || !extra_params.is_empty() || numbered_parameters(node).is_some_and(|n| n > 0) {
        return None;
    }
    // Not a body that reads an ivar (the class's, there) or leaves the lambda (`return`), which no assignment can hold.
    fn unmovable(e: &Expr) -> bool {
        if matches!(&*e.node, ExprNode::Ivar { .. } | ExprNode::Return { .. } | ExprNode::Next { .. } | ExprNode::Break { .. }) {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || unmovable(c));
        found
    }
    if unmovable(body) {
        return None;
    }
    let mut body = body.clone();
    to_class(&mut body);
    Some(body)
}

fn parse_format(value: &Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    use crate::dialect::ValidationRule;
    if let Some((pattern, flags)) = resolve_format_regex(value, class_consts) {
        return RuleParse::Rule(BuiltRule::bare(ValidationRule::Format {
            pattern,
            flags,
            without: false,
            allow_nil: None,
            allow_blank: None,
        }));
    }
    if value.as_regular_expression_node().is_some()
        || value.as_interpolated_regular_expression_node().is_some()
    {
        // A flagged literal with a flag no target can reproduce exactly
        // (`/a/x`), or an interpolation this build can't flatten, is not
        // the pattern the lowerer emits.
        return RuleParse::Gap(vec!["format: with".to_string()]);
    }
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec!["format".to_string()]);
    };
    let mut with_pattern: Option<(String, String)> = None;
    let mut without_pattern: Option<(String, String)> = None;
    let mut allow_nil = None;
    let mut allow_blank = None;
    let mut built = BuiltRule::bare(ValidationRule::Format {
        pattern: String::new(),
        flags: String::new(),
        without: false,
        allow_nil: None,
        allow_blank: None,
    });
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push("format".to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push("format".to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            "prepend" => {} // Read once by parse_validator.
            "with" => match resolve_format_regex(&child, class_consts) {
                Some(resolved) => with_pattern = Some(resolved),
                None => gaps.push("format: with".to_string()),
            },
            "without" => match resolve_format_regex(&child, class_consts) {
                Some(resolved) => without_pattern = Some(resolved),
                None => gaps.push("format: without".to_string()),
            },
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => {
                push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps)
            }
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(flag) => allow_nil = Some(flag),
                None => gaps.push("allow_nil".to_string()),
            },
            "allow_blank" => match super::super::util::bool_value(&child) {
                Some(flag) => allow_blank = Some(flag),
                None => gaps.push("allow_blank".to_string()),
            },
            "message" => push_message(&child, "format", false, class_consts, &mut built),
            other => gaps.push(format!("format: {other}")),
        }
    }
    if !gaps.is_empty() {
        return built.gap(gaps);
    }
    match (with_pattern, without_pattern) {
        (Some((pattern, flags)), None) => {
            built.rule = ValidationRule::Format { pattern, flags, without: false, allow_nil, allow_blank };
            RuleParse::Rule(built)
        }
        (None, Some((pattern, flags))) => {
            built.rule = ValidationRule::Format { pattern, flags, without: true, allow_nil, allow_blank };
            RuleParse::Rule(built)
        }
        (Some(_), Some(_)) => built.gap(vec!["format: without".to_string()]),
        (None, None) => built.gap(vec!["format: with".to_string()]),
    }
}

/// Resolve a `format: { with: … }` value (or a bare `format: /…/`
/// shorthand) to the regex literal it names, restricted to the flag
/// combinations every emit target this build ships can reproduce with
/// Ruby's exact meaning: no flags, `i` (case-insensitive) alone, `m`
/// (Ruby's dot-matches-newline) alone, or both together. `x`
/// (extended) has no faithful JS equivalent and `o` / an encoding flag
/// changes match semantics in ways no target mirrors, so either one
/// stays a gap rather than silently dropping. The value can be a
/// direct `/pattern/flags` literal, a model constant assigned one
/// (`NAME_RE`, `.freeze`d or aliased), or a constant assigned an
/// interpolation of exactly one other such constant whose flags agree
/// (`ClassConsts::regex` flattens that case).
fn resolve_format_regex(
    node: &Node<'_>,
    class_consts: &super::ClassConsts,
) -> Option<(String, String)> {
    let (pattern, flags) = class_consts
        .regex(node)
        .or_else(|| stdlib_regexp_constant(node, class_consts))
        .or_else(|| stdlib_regexp_call(node, class_consts))?;
    if flags.chars().all(|c| matches!(c, 'i' | 'm')) {
        Some((pattern, flags))
    } else {
        None
    }
}

/// A well-known Regexp constant of Ruby's standard library, named by
/// its full path (`URI::MailTo::EMAIL_REGEXP`), folded to its
/// `(source, flags)`. Consulted only after the class body's own
/// constants fail to resolve the value. The rooted spelling
/// (`::URI::MailTo::EMAIL_REGEXP`) always names the standard-library
/// constant. The unrooted one resolves lexically, so it folds only when
/// nothing could shadow its first segment: the class is not nested in
/// a module or class, its body defines no constant, module, or class by
/// that name, and no app class or module (so no app superclass or
/// included module) defines one either. Otherwise it stays the gap.
/// Neither spelling folds when the app itself defines or reopens the
/// top-level namespace (`URI = …`, `module URI`, `URI::MailTo` in
/// `lib/`), since it may have replaced the standard value.
///
/// Each entry is copied verbatim from
/// `ruby -ruri -e 'p CONST.source, CONST.options'` on Ruby 4.0, so the
/// rule is the one writing that literal inline would give (prism's
/// unescaped `/…\/…/` source equals Ruby's `Regexp#source`, `\#`
/// included). Any other constant stays the gap; a method that builds a
/// regex is [`stdlib_regexp_call`]'s.
/// `URI::MailTo::EMAIL_REGEXP.source` on Ruby 4.0, shared between validation
/// format folding and the post-analyze lowering for general constant reads.
pub(crate) const URI_MAILTO_EMAIL_REGEXP_SOURCE: &str = r"\A[a-zA-Z0-9.!\#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*\z";

fn stdlib_regexp_constant(node: &Node<'_>, class_consts: &super::ClassConsts) -> Option<(String, String)> {
    let (source, flags) = match stdlib_path(node, class_consts)?.as_str() {
        "URI::MailTo::EMAIL_REGEXP" => (URI_MAILTO_EMAIL_REGEXP_SOURCE, ""),
        _ => return None,
    };
    Some((source.to_string(), flags.to_string()))
}

/// `URI::DEFAULT_PARSER.make_regexp` (or the `RFC2396_PARSER` /
/// `RFC3986_PARSER` spelling, the same Regexp on Ruby 4.0), with no
/// schemes, under the same shadowing rules as [`stdlib_regexp_constant`].
///
/// Ruby's value is a 1440-character extended-mode (`/x`) pattern with
/// `(?#…)` comments and a `(?!//)` lookahead, which no strict target's
/// regex engine reads as Ruby does. It has no anchors, and everything
/// after the scheme's `:` is optional: the opaque and hierarchical parts,
/// the authority after a `//` (so a `//` matches with an empty one),
/// the path, query and fragment. So `match?` on it, which is all a format
/// rule asks, is true exactly when the string holds a scheme and its
/// colon: `[a-zA-Z][a-zA-Z0-9+.-]*:` (Ruby's `\d` is ASCII only, and the
/// `-` goes last so no target reads an escape). That pattern is what the
/// rule gets. With schemes
/// (`make_regexp(%w[http https])`) the pattern adds a lookahead on them
/// and stays the gap.
fn stdlib_regexp_call(node: &Node<'_>, class_consts: &super::ClassConsts) -> Option<(String, String)> {
    let call = node.as_call_node()?;
    if super::super::util::constant_id_str(&call.name()) != "make_regexp"
        || call.arguments().is_some()
        || call.block().is_some()
    {
        return None;
    }
    match stdlib_path(&call.receiver()?, class_consts)?.as_str() {
        "URI::DEFAULT_PARSER" | "URI::RFC2396_PARSER" | "URI::RFC3986_PARSER" => {
            Some(("[a-zA-Z][a-zA-Z0-9+.-]*:".to_string(), String::new()))
        }
        _ => None,
    }
}

/// A constant path (`URI::MailTo`, `::URI::DEFAULT_PARSER`) joined with
/// `::`, when it can only name the standard-library constant (see
/// [`stdlib_regexp_constant`]).
fn stdlib_path(node: &Node<'_>, class_consts: &super::ClassConsts) -> Option<String> {
    /// The path's segments, and whether it starts with `::`.
    fn segments(node: &Node<'_>, out: &mut Vec<String>) -> Option<bool> {
        if let Some(c) = node.as_constant_read_node() {
            out.push(super::super::util::constant_id_str(&c.name()).to_string());
            return Some(false);
        }
        let p = node.as_constant_path_node()?;
        let rooted = match p.parent() {
            Some(parent) => segments(&parent, out)?,
            None => true,
        };
        out.push(super::super::util::constant_id_str(&p.name()?).to_string());
        Some(rooted)
    }
    node.as_constant_path_node()?;
    let mut path = Vec::new();
    let rooted = segments(node, &mut path)?;
    // An app that defines or reopens the top-level namespace may have
    // replaced the standard value: neither spelling folds then.
    if class_consts.app_defines_top_level(path.first()?) {
        return None;
    }
    if !rooted && !class_consts.resolves_at_top_level(path.first()?) {
        return None;
    }
    Some(path.join("::"))
}

/// `length: { minimum: N, maximum: M }`. `is:`, `in:`, and `within:`
/// change which lengths Rails accepts; they are a gap, not a silent
/// drop beside a bound this build does lower.
fn parse_length_rule(value: &ruby_prism::Node<'_>, file: &str, class_consts: &super::ClassConsts) -> RuleParse {
    use crate::dialect::ValidationRule;
    let Some(elements) = hash_elements(value) else {
        return RuleParse::Gap(vec!["length".to_string()]);
    };
    let mut min: Option<u32> = None;
    let mut max: Option<u32> = None;
    let mut is: Option<u32> = None;
    let mut allow_nil: Option<bool> = None;
    let mut message: Option<String> = None;
    let mut built = BuiltRule::bare(ValidationRule::Length {
        min: None,
        max: None,
        is: None,
        message: None,
        allow_nil: None,
    });
    let mut gaps = Vec::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else {
            gaps.push("length".to_string());
            continue;
        };
        let Some(key) = symbol_value(&assoc.key()) else {
            gaps.push("length".to_string());
            continue;
        };
        let child = assoc.value();
        match key.as_str() {
            "prepend" => {} // Read once by parse_validator.
            "minimum" | "maximum" => match class_consts.integer(&child) {
                Some(n) if n >= 0 => {
                    let n = n as u32;
                    if key.as_str() == "minimum" {
                        min = Some(n);
                    } else {
                        max = Some(n);
                    }
                }
                _ => gaps.push(format!("length: {key}")),
            },
            "allow_nil" => match super::super::util::bool_value(&child) {
                Some(flag) => allow_nil = Some(flag),
                None => gaps.push("length: allow_nil".to_string()),
            },
            "message" => {
                built.message_translation = translated_message(&child);
                if built.message_translation.is_some() {
                    message = None;
                    built.message_key = None;
                } else if let Some(sym) = symbol_value(&child) {
                    built.message_key = Some(Symbol::from(sym.as_str()));
                    message = None;
                } else if let Some(text) = class_consts.string_expr(&child) {
                    message = Some(text);
                    built.message_key = None;
                } else {
                    built.message_gaps.push("length: message".to_string());
                }
            }
            "too_long" | "too_short" | "wrong_length" => built.message_gaps.push(format!("length: {key}")),
            "on" => match context_guard(&child) {
                Some(guard) => built.on_guard = Some(guard),
                None => gaps.push("on".to_string()),
            },
            "if" => push_condition(&child, file, &mut built.if_cond, "if", &mut gaps),
            "unless" => {
                push_condition(&child, file, &mut built.unless_cond, "unless", &mut gaps)
            }
            "is" => match class_consts.integer(&child) {
                Some(n) if n >= 0 => is = Some(n as u32),
                _ => gaps.push("length: is".to_string()),
            },
            // Rails reads `in:`/`within:` as the minimum and maximum, with their messages
            "in" | "within" => match bound_range(&child, class_consts) {
                // Not an empty exclusive range (`0...0`): its max is nil, which Rails rejects at load.
                Some(range) if range.begin >= 0.0 && range.end >= range.begin && !(range.exclusive && range.end <= range.begin) => {
                    min = Some(range.begin as u32);
                    max = Some(if range.exclusive { range.end as u32 - 1 } else { range.end as u32 });
                }
                _ => gaps.push(format!("length: {key}")),
            },
            other => gaps.push(format!("length: {other}")),
        }
    }
    if !gaps.is_empty() {
        return built.gap(gaps);
    }
    if min.is_none() && max.is_none() && is.is_none() {
        return built.gap(vec!["length".to_string()]);
    }
    built.rule = ValidationRule::Length {
        min,
        max,
        is,
        message,
        allow_nil,
    };
    RuleParse::Rule(built)
}

/// A numericality bound: a number literal, or an integer constant of the
/// class (`less_than_or_equal_to: MAX_SCORE`).
fn bound_value(node: &Node<'_>, class_consts: &super::ClassConsts) -> Option<f64> {
    // An Integer bound, literal or folded (`LIMIT - 1`, `2**63`), compared
    // as a Float only when that Float is the same number: `2**63` is,
    // `2**63 + 1` is not, and stays the gap rather than a rounded bound.
    if let Some(n) = class_consts.int_expr(node) {
        let f = n as f64;
        return (f as i128 == n).then_some(f);
    }
    number_value(node)
}

/// `in: a..b` / `in: (a...b)` for numericality: both ends are Integer
/// bounds (literals, constants, Integer arithmetic). A Float end stays
/// the gap: the range is stored as `f64`, and Rails' message prints it
/// with `Range#inspect`, which shows `1.0..3.0` where an Integer range
/// shows `1..3`.
fn bound_range(node: &Node<'_>, class_consts: &super::ClassConsts) -> Option<crate::dialect::InclusionRange> {
    class_consts.range(node)
}

fn number_value(node: &Node<'_>) -> Option<f64> {
    if let Some(n) = super::super::util::integer_value(node) {
        return Some(n as f64);
    }
    node.as_float_node().map(|float| float.value())
}

enum InclusionSpec {
    List(Vec<Literal>),
    Range(crate::dialect::InclusionRange),
    /// A set the record answers at validation time (`in: ->(r) { … }`).
    Call(crate::expr::Expr),
}

/// The membership (`inclusion:`) or non-membership (`exclusion:`) rule for
/// an `in:` value.
fn set_rule(spec: InclusionSpec, exclusion: bool) -> crate::dialect::ValidationRule {
    use crate::dialect::ValidationRule;
    let (values, range) = match spec {
        InclusionSpec::List(values) => (values, None),
        InclusionSpec::Range(range) => (Vec::new(), Some(range)),
        InclusionSpec::Call(set) if exclusion => return ValidationRule::ExclusionCall { set },
        InclusionSpec::Call(set) => return ValidationRule::InclusionCall { set },
    };
    if exclusion {
        ValidationRule::Exclusion { values, range }
    } else {
        ValidationRule::Inclusion { values, range }
    }
}

fn set_label(kind: &ValidatesKind) -> &'static str {
    if matches!(kind, ValidatesKind::Exclusion) { "exclusion" } else { "inclusion" }
}

/// An array is list membership. A numeric range stays a range:
/// `Range#include?` covers the numbers between the endpoints, which a
/// list of the integers in between does not.
fn inclusion_values(node: &Node<'_>, class_consts: &super::ClassConsts) -> Option<InclusionSpec> {
    // `in: (MODES)` / `inclusion: ([…])`: the parentheses only group.
    if let Some(inner) = super::single_parenthesized(node) {
        return inclusion_values(&inner, class_consts);
    }
    // A list, range, or hash constant of the class (`in: MODES`, `MODES = %w[a b].freeze`),
    // or of another owner (`in: Fasp::DATA_CATEGORIES`, `in: CaseQueue::SAMPLE_RANGE`).
    if node.as_constant_read_node().is_some() || node.as_constant_path_node().is_some() || node.as_call_node().is_some() {
        if let Some(list) = class_consts.list(node) {
            return Some(InclusionSpec::List(list));
        }
        if let Some(range) = class_consts.range(node) {
            return Some(InclusionSpec::Range(range));
        }
        // A Hash constant: Rails asks `NAME.include?(value)`, which is
        // `key?`. That compares with `eql?`, so a numeric key does not
        // hold an equal number of the other class (`{ 1 => … }` and
        // `1.0`) as the list check would: only non-numeric keys fold.
        let keys = class_consts.hash_keys_of(node)?;
        if keys.iter().any(|k| matches!(k, Literal::Int { .. } | Literal::Float { .. })) {
            return None;
        }
        return Some(InclusionSpec::List(keys));
    }
    if node.as_array_node().is_some() {
        return class_consts.list(node).map(InclusionSpec::List);
    }
    // Integer endpoints that fold (`1..MAX_POSITION`, `(LIMIT - 2)..LIMIT`),
    // as numericality's `in:` reads them; a Float literal end falls through.
    if let Some(range) = class_consts.range(node) {
        return Some(InclusionSpec::Range(range));
    }
    let range = node.as_range_node()?;
    let left = number_value(&range.left()?)?;
    let right = number_value(&range.right()?)?;
    Some(InclusionSpec::Range(crate::dialect::InclusionRange {
        begin: left,
        end: right,
        exclusive: range.is_exclude_end(),
    }))
}

/// `in: ->(record) { body }`, `in: -> { body }`, `lambda { |r| … }`,
/// `proc { … }` or `in: :method` (Rails' `ResolveValue`): a zero-arity
/// callable runs on the record (`instance_exec`), so its body reads as
/// written in the record's method; a one-parameter callable is called
/// with the record (`value.call(record)`), so its parameter becomes
/// `self`; a Symbol is that method of the record. A one-parameter body
/// keeps the class body's `self` in Rails, so one that calls a method
/// without a receiver or reads `self` would run on the record here, not
/// the class: it stays a gap, as does anything else (more parameters, a
/// body ingest can't read).
fn inclusion_call(
    node: &Node<'_>,
    file: &str,
    class_consts: Option<&super::ClassConsts>,
) -> Option<InclusionSpec> {
    use crate::expr::{Expr, ExprNode};
    if let Some(name) = symbol_value(node) {
        return Some(InclusionSpec::Call(Expr::new(
            crate::span::Span::synthetic(),
            ExprNode::Send { recv: None, method: Symbol::from(name.as_str()), args: vec![], block: None, parenthesized: false },
        )));
    }
    let expr = super::super::expr::ingest_expr(node, file).ok()?;
    let lambda = match &*expr.node {
        ExprNode::Lambda { .. } => expr.clone(),
        // `lambda { |r| … }` / `proc { … }` / `Proc.new { … }`.
        ExprNode::Send { recv, method, args, block: Some(block), .. }
            if args.is_empty()
                && matches!(&*block.node, ExprNode::Lambda { .. })
                && match recv {
                    None => matches!(method.as_str(), "lambda" | "proc"),
                    Some(r) => method.as_str() == "new" && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Proc"),
                } =>
        {
            block.clone()
        }
        // A set computed from constants (`in: DATE_FORMATS.map(&:last)`, `I18n.available_locales.map(&:to_s)`)
        // or a bare untainted value constant whose definition uses splats or runtime methods (`in: RESERVED_KEYS`):
        // Rails evaluates it once as the class loads; with no read of self and no subsequent reassignment or
        // mutation (`!tainted_names.contains`), it is the same set at validation time. Not one rooted at a class
        // (`PtySession.drivers.keys`): an enum recipient's stored values may not be the labels Rails validates,
        // which the enum fold decides.
        ExprNode::Send { recv: Some(_), .. }
            if !reads_implicit_self(&expr) && rooted_at_a_value_constant(&expr) =>
        {
            return Some(InclusionSpec::Call(expr));
        }
        ExprNode::Const { path }
            if path.len() == 1
                && !reads_implicit_self(&expr)
                && rooted_at_a_value_constant(&expr)
                && class_consts.is_some_and(|cc| {
                    cc.runtime_array_names.contains(path[0].as_str())
                        && !cc.tainted_names.contains(path[0].as_str())
                }) =>
        {
            return Some(InclusionSpec::Call(expr));
        }
        // Another owner's list the app may change, or reach by reflection: no fixed copy, but the object itself.
        ExprNode::Const { path }
            if class_consts.is_some_and(|cc| {
                let written: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
                cc.live_foreign_lists.contains(written.join("::").as_str())
            }) =>
        {
            return Some(InclusionSpec::Call(expr));
        }
        _ => return None,
    };
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*lambda.node else {
        return None;
    };
    if !extra_params.is_empty() || params.len() > 1 {
        return None;
    }
    // `-> { _1.allowed }` takes one parameter (arity 1, so Rails calls it
    // with the record), which the parsed lambda does not list. Two or more
    // (`_1`, `_2`) make Rails raise `ArgumentError`: a gap.
    let numbered = match numbered_parameters(node) {
        Some(0) | None => None,
        Some(1) => Some(Symbol::from("_1")),
        Some(_) => return None,
    };
    let mut body = body.clone();
    if let Some(param) = params.first().or(numbered.as_ref()) {
        if reads_implicit_self(&body) {
            return None;
        }
        replace_var_with_self(&mut body, param);
    }
    Some(InclusionSpec::Call(body))
}

/// The receiver chain under `e` starts at a constant holding a value (`DATE_FORMATS`, `Period::PERIODS`) or at
/// `I18n.available_locales`, not at a class.
fn rooted_at_a_value_constant(e: &crate::expr::Expr) -> bool {
    use crate::expr::ExprNode;
    match &*e.node {
        // Not `I18n.t(…)`, whose value is the request's locale's: only the locale list is the same set however late.
        ExprNode::Send { recv: Some(r), method, .. }
            if method.as_str() == "available_locales" && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["I18n"])) =>
        {
            true
        }
        ExprNode::Send { recv: Some(r), .. } => rooted_at_a_value_constant(r),
        ExprNode::Const { path } => {
            let names: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
            names.last().is_some_and(|n| n.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
        }
        _ => false,
    }
}

/// The highest numbered parameter (`_1`, `_2`, …) a lambda literal or a
/// `lambda`/`proc`/`Proc.new` block reads, or `None` when it declares none.
fn numbered_parameters(node: &Node<'_>) -> Option<u8> {
    let params = if let Some(lambda) = node.as_lambda_node() {
        lambda.parameters()
    } else {
        node.as_call_node()?.block()?.as_block_node()?.parameters()
    };
    Some(params?.as_numbered_parameters_node()?.maximum())
}

/// Whether `e` calls a method without a receiver or reads `self`.
fn reads_implicit_self(e: &crate::expr::Expr) -> bool {
    use crate::expr::ExprNode;
    if matches!(&*e.node, ExprNode::SelfRef | ExprNode::Send { recv: None, .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || reads_implicit_self(c));
    found
}

/// The record a callable `in:` is given is the validating record itself.
/// A nested block that names a parameter the same rebinds it, so its body
/// is left alone.
fn replace_var_with_self(e: &mut crate::expr::Expr, name: &Symbol) {
    use crate::expr::ExprNode;
    match &*e.node {
        ExprNode::Var { name: n, .. } if n == name => {
            *e = crate::expr::Expr::new(e.span, ExprNode::SelfRef);
            return;
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. }
            if params.contains(name)
                || rest_param.as_ref() == Some(name)
                || block_param.as_ref() == Some(name)
                || extra_params.iter().any(|p| p.name == *name) =>
        {
            return;
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| replace_var_with_self(c, name));
}

fn literal_atom(node: &Node<'_>) -> Option<Literal> {
    if let Some(text) = string_value(node) {
        return Some(Literal::Str { value: text });
    }
    if let Some(text) = symbol_value(node) {
        return Some(Literal::Sym {
            value: Symbol::from(text.as_str()),
        });
    }
    if let Some(n) = super::super::util::integer_value(node) {
        return Some(Literal::Int { value: n });
    }
    if let Some(float) = node.as_float_node() {
        return Some(Literal::Float {
            value: float.value(),
        });
    }
    if let Some(flag) = super::super::util::bool_value(node) {
        return Some(Literal::Bool { value: flag });
    }
    node.as_nil_node().is_some().then_some(Literal::Nil)
}


/// `validates_length_of :password, within: 6..128, allow_blank: true` as the `validates` call Rails makes of it
/// (`validates_with LengthValidator, _merge_attributes(attr_names)`): the validator's own options in its hash, the
/// ones `validates` hands every validator beside it. Padded to the call's offset in its file, so the spans read back
/// land where it is written.
pub(super) fn validates_of_as_validates(call: &ruby_prism::CallNode<'_>, file: &str) -> Option<String> {
    const SHARED: &[&str] = &["if", "unless", "on", "allow_blank", "allow_nil", "strict"];
    let name = String::from_utf8_lossy(call.name().as_slice()).into_owned();
    let kind = name.strip_prefix("validates_")?.strip_suffix("_of")?;
    let kind = match kind {
        "size" => "length",
        "presence" | "absence" | "uniqueness" | "length" | "acceptance" | "confirmation" | "comparison" => kind,
        _ => return None,
    };
    let text = |n: &Node<'_>| String::from_utf8_lossy(n.location().as_slice()).into_owned();
    let mut attrs = Vec::new();
    let mut own = Vec::new();
    let mut shared = Vec::new();
    let args: Vec<Node<'_>> = call.arguments()?.arguments().iter().collect();
    for (i, arg) in args.iter().enumerate() {
        if super::super::util::symbol_or_string_value(arg).is_some() {
            attrs.push(text(arg));
            continue;
        }
        let elements: Vec<Node<'_>> = if let Some(h) = arg.as_keyword_hash_node() {
            h.elements().iter().collect()
        } else if let Some(h) = arg.as_hash_node() {
            h.elements().iter().collect()
        } else {
            return None;
        };
        if i + 1 != args.len() {
            return None;
        }
        for element in elements {
            let assoc = element.as_assoc_node()?;
            let key = symbol_value(&assoc.key())?;
            if SHARED.contains(&key.as_str()) { shared.push(text(&element)) } else { own.push(text(&element)) }
        }
    }
    if attrs.is_empty() {
        return None;
    }
    let rule = if own.is_empty() { format!("{kind}: true") } else { format!("{kind}: {{ {} }}", own.join(", ")) };
    let written = std::iter::once(attrs.join(", ")).chain(std::iter::once(rule)).chain(shared).collect::<Vec<_>>().join(", ");
    let start = call.location().start_offset();
    let padding = super::super::sources::with_text(file, |t| {
        t.as_bytes().get(..start).map(|b| b.iter().map(|&c| if c == b'\n' { '\n' } else { ' ' }).collect::<String>())
    })
    .flatten()
    .unwrap_or_default();
    Some(format!("{padding}validates {written}\n"))
}
