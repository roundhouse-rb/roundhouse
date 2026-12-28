//! `new(...)` with no receiver (or `self.new(...)`) in a class method hands
//! its arguments to `initialize`, as `Klass.new(...)` does. Only a constant
//! receiver used to count as evidence for `initialize`'s parameters, so a
//! value object built by its own factory (`def self.parse(...) = new(...)`)
//! kept every parameter, every ivar and every `attr_reader` untyped.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::ty::Ty;

const PERIOD: &str = r#"class Period
  DEFAULT = "30d".freeze

  attr_reader :key, :from_date

  def self.parse(key)
    return custom(Date.new(2026, 1, 1)) if key.nil?

    new(key: key.to_s, from_date: Date.new(2026, 12, 1))
  end

  def self.custom(date)
    self.new(key: DEFAULT, from_date: date)
  end

  def initialize(key:, from_date: nil)
    @key = key
    @from_date = from_date
  end

  def label = from_date&.iso8601
  def shown_key = key
end

class Report
  def self.period_label(param) = Period.parse(param).label
end
"#;

fn method_ty(app: &roundhouse::App, class: &str, method: &str) -> Option<Ty> {
    app.library_classes
        .iter()
        .find(|c| c.name.0.as_str() == class)
        .and_then(|c| c.methods().find(|m| m.name.as_str() == method))
        .and_then(|m| m.body.ty.clone())
}

#[test]
fn a_class_side_new_types_initialize_and_the_readers_on_its_ivars() {
    for path in ["lib/period.rb", "app/models/period.rb"] {
        let tree = HashMap::from([(PathBuf::from(path), PERIOD.as_bytes().to_vec())]);
        let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
        roundhouse::session::analyze_and_lower(&mut app);
        let string_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
        assert_eq!(method_ty(&app, "Period", "label"), Some(string_or_nil.clone()), "{path}");
        assert_eq!(method_ty(&app, "Report", "period_label"), Some(string_or_nil), "{path}");
        assert_eq!(method_ty(&app, "Period", "shown_key"), Some(Ty::Str), "{path}");
    }
}

/// An instance-side `new` is some other method, and a module has no
/// constructor: neither is evidence for `initialize`.
#[test]
fn an_instance_side_new_is_not_evidence_for_initialize() {
    let source = r#"class Builder
  attr_reader :name

  def initialize(name)
    @name = name
  end

  def new(other) = other
  def copy = new(42)
  def shown = name
end
"#;
    let tree = HashMap::from([(PathBuf::from("lib/builder.rb"), source.as_bytes().to_vec())]);
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let shown = method_ty(&app, "Builder", "shown");
    assert!(!format!("{shown:?}").contains("Int"), "{shown:?}");
}
