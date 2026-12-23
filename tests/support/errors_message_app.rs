//! The app and script `emit_and_run::errors_message` and its Spinel lane share: `errors.add` with a type and a `message:`
//! of its own. Every expected answer is Rails 8.1's.

use super::emit_and_run;

pub(crate) fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("config/locales/en.yml", "en:\n  activerecord:\n    errors:\n      models:\n        parcel:\n          worded: \"on any\"\n          attributes:\n            name:\n              worded: \"in the locale\"\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"parcels\", force: :cascade do |t|\n    t.string \"name\"\n    t.integer \"weight\"\n  end\nend\n")
        .write(
            "app/models/parcel.rb",
            r#"class Parcel < ApplicationRecord
  validate :told_why

  def told_why
    errors.add(:name, :invalid, message: "is wrong") if name == "literal"
    errors.add(:name, :taken, message: "is #{name}") if name == "built"
    errors.add(:weight, :too_heavy, message: limit_text) if name == "called"
    errors.add(:base, :closed, message: "All shut") if name == "base"
    errors.add(:name, :invalid, message: "is lax", strict: false) if name == "lax"
    errors.add(:weight, :too_big, message: "over %{count}", count: 3) if name == "counted"
    errors.add(:weight, :odd, message: "bad %{value}") if name == "valued"
    errors.add(:weight, :odd, message: told_value) if name == "computed"
    errors.add(:base, :closed, message: "got <%{value}>") if name == "whole"
    errors.add(:weight, :odd, message: "bad %{value}", count: lighten) if name == "late"
    errors.add(:name, :worded, message: "not this") if name == "translated"
    errors.add(:weight, :worded, message: "but this") if name == "untranslated"
    errors.add(:weight, :too_big, count: lighten, message: "over #{weight}") if name == "ordered"
  end

  def told
    valid?
    [errors.to_a, errors.map { |e| e.type }]
  end

  def odd?
    valid?
    errors.added?(:weight, :odd)
  end

  def told_value
    "saw %{value}"
  end

  def lighten
    self.weight = 3
  end

  def limit_text
    "must be under " + weight.to_s
  end
end
"#,
        )
}

pub(crate) const SCRIPT: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
told = ->(name) { Parcel.new(name: name, weight: 5).told }
check "a literal", told.call("literal"), [["Name is wrong"], [:invalid]]
check "a built one", told.call("built"), [["Name is built"], [:taken]]
check "one a method answers", told.call("called"), [["Weight must be under 5"], [:too_heavy]]
check "on the record", told.call("base"), [["All shut"], [:closed]]
check "strict turned off", told.call("lax"), [["Name is lax"], [:invalid]]
check "with an interpolation", told.call("counted"), [["Weight over 3"], [:too_big]]
check "the attribute's value", told.call("valued"), [["Weight bad 5"], [:odd]]
check "in a computed message", told.call("computed"), [["Weight saw 5"], [:odd]]
check "of the record, none", told.call("whole"), [["got <>"], [:closed]]
check "read after the options", told.call("late"), [["Weight bad 3"], [:odd]]
check "and is no option of the error", Parcel.new(name: "valued", weight: 5).odd?, true
check "the model's own text for the attribute is first", told.call("translated"), [["Name in the locale"], [:worded]]
check "but not its text for any", told.call("untranslated"), [["Weight but this"], [:worded]]
check "the options run in their order", told.call("ordered"), [["Weight over 3"], [:too_big]]
"##;
