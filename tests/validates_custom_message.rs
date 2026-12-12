//! A literal String `message:` in a validator's own hash. Rails uses it in
//! place of the default message (after a model-specific translation, if
//! the app defines one), interpolating `%{value}`, `%{attribute}`,
//! `%{model}` and, where the error supplies one, `%{count}`. It was a
//! reported gap ("format: message: not supported") that refused the call.
//!
//! A Symbol message (an i18n key), a Proc, and a String that names an
//! interpolation the rule cannot always supply (`%{count}` on
//! numericality, whose "is not a number" error has no count: Rails raises
//! `I18n::MissingInterpolationArgument`; an unknown `%{name}`) stay the
//! gap, and the rule runs with its default message: it accepts and rejects
//! the records Rails does. `%%` is I18n's literal `%`, so `%%{shape}` names nothing and
//! lowers. A call-level `message:` is not a Rails option at all (`validates`
//! raises "Unknown validator: 'MessageValidator'").

const MODEL: &str = r#"class Widget < ApplicationRecord
  validates :code, format: { with: /\A[A-Z0-9]+\z/, message: "is not a valid code (%{value})" }
  validates :name, presence: { message: "must be given" }, length: { maximum: 3 }
  validates :kind, inclusion: { in: %w[a b], message: "%{value} is not a kind" }
  validates :score, numericality: { greater_than: 1, message: "must exceed the minimum" }
  validates :title, exclusion: { in: %w[admin], message: "is reserved for %{model}" }
  validates :slug, uniqueness: { message: "is used by %{attribute}" }
  validates :escaped, presence: { message: "100%% needed, not %%{shape}" }
  validates :bounded, presence: { message: "must be %< 10" }

  validates :keyed, presence: { message: :custom_key }
  validates :called, presence: { message: -> { "computed" } }
  validates :counted, numericality: { greater_than: 1, message: "must exceed %{count}" }
  validates :unknown, format: { with: /\Ax\z/, message: "needs %{shape}" }
  validates :formatted, presence: { message: "needs %<count>d" }
end
"#;

fn ingest() -> (roundhouse::Model, Vec<String>) {
    roundhouse::ingest::survey::activate();
    let (model, diags) = roundhouse::ingest::prism::scope(|| {
        roundhouse::ingest::ingest_model(MODEL.as_bytes(), "app/models/widget.rb", &roundhouse::schema::Schema::default(), &Default::default())
            .unwrap()
            .unwrap()
    });
    let _ = roundhouse::ingest::survey::drain();
    let warnings = diags
        .into_iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Warning)
        .map(|d| d.message)
        .collect();
    (model, warnings)
}

fn lowered(model: &roundhouse::Model, attr: &str) -> bool {
    model.body.iter().any(|item| matches!(item,
        roundhouse::dialect::ModelBodyItem::Validation { validation, .. }
            if validation.attribute.as_str() == attr && !validation.rules.is_empty()))
}

#[test]
fn a_string_message_lowers_on_every_rule_kind() {
    let (model, warnings) = ingest();
    for attr in ["code", "name", "kind", "score", "title", "slug", "escaped", "bounded"] {
        assert!(lowered(&model, attr), "{attr} lowers: {warnings:?}");
        assert!(!warnings.iter().any(|w| w.contains(&format!("validates :{attr},"))), "{attr}: {warnings:?}");
    }
}

#[test]
fn other_messages_stay_the_gap_with_the_default_message() {
    let (model, warnings) = ingest();
    for attr in ["keyed", "called", "counted", "unknown", "formatted"] {
        assert!(lowered(&model, attr), "{attr} keeps its rule");
        assert!(
            !model.body.iter().any(|item| matches!(item,
                roundhouse::dialect::ModelBodyItem::Validation { validation, .. }
                    if validation.attribute.as_str() == attr && validation.message.is_some())),
            "{attr} runs with the default message"
        );
        assert!(
            warnings.iter().any(|w| w.contains(&format!("validates :{attr},")) && w.contains("message option not lowered; the rule runs with its default message")),
            "{attr}: {warnings:?}"
        );
    }
}

#[test]
fn interpolated_constant_and_joined_list_messages_fold_while_symbol_const_stays_gap() {
    let src = r#"class Widget < ApplicationRecord
  NAME_MAX = 60
  EFFORTS = %w[low medium high].freeze
  TRANSPORTS = { "stdio" => "Stdio", "http" => "HTTP" }.freeze
  STATIC_MSG = "cannot be blank".freeze
  SYM_KEY = :custom_key

  validates :name, length: { maximum: NAME_MAX, message: "at most #{NAME_MAX} chars" }
  validates :effort, inclusion: { in: EFFORTS, message: "must be one of: #{EFFORTS.join(', ')}" }
  validates :transport, inclusion: { in: TRANSPORTS.keys, message: "use #{TRANSPORTS.keys.join(' / ')}" }
  validates :title, presence: { message: STATIC_MSG }
  validates :keyed, presence: { message: SYM_KEY }
end
"#;
    roundhouse::ingest::survey::activate();
    let (model, diags) = roundhouse::ingest::prism::scope(|| {
        roundhouse::ingest::ingest_model(
            src.as_bytes(),
            "app/models/widget.rb",
            &roundhouse::schema::Schema::default(),
            &Default::default(),
        )
        .unwrap()
        .unwrap()
    });
    let _ = roundhouse::ingest::survey::drain();
    let warnings: Vec<String> = diags
        .into_iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Warning)
        .map(|d| d.message)
        .collect();
    let find_msg = |attr: &str| -> Option<String> {
        model.body.iter().find_map(|item| match item {
            roundhouse::dialect::ModelBodyItem::Validation { validation, .. }
                if validation.attribute.as_str() == attr =>
            {
                validation.message.clone().or_else(|| {
                    validation.rules.iter().find_map(|r| match r {
                        roundhouse::dialect::ValidationRule::Length { message, .. } => message.clone(),
                        _ => None,
                    })
                })
            }
            _ => None,
        })
    };
    assert_eq!(find_msg("name").as_deref(), Some("at most 60 chars"), "{warnings:?}");
    assert_eq!(find_msg("effort").as_deref(), Some("must be one of: low, medium, high"), "{warnings:?}");
    assert_eq!(find_msg("transport").as_deref(), Some("use stdio / http"), "{warnings:?}");
    assert_eq!(find_msg("title").as_deref(), Some("cannot be blank"), "{warnings:?}");
    for attr in ["name", "effort", "transport", "title"] {
        assert!(!warnings.iter().any(|w| w.contains(&format!("validates :{attr},"))), "{attr}: {warnings:?}");
    }
    // A Symbol constant is an I18n key in Rails, never a literal message string.
    assert!(find_msg("keyed").is_none());
    assert!(warnings.iter().any(|w| w.contains("validates :keyed,") && w.contains("message")), "{warnings:?}");
}
