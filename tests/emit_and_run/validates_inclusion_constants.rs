use super::emit_and_run;

/// `inclusion: { in: NAME }` / `validates_inclusion_of … in: NAME` with
/// `NAME` a list constant of the model (`%w[…].freeze`, `%i[…]`, an
/// array literal, or another list constant). Ingest only read an array
/// literal written in place, so a constant list was a reported gap and the
/// call was refused. The list keeps each element's kind: Rails'
/// `include?` tells a Symbol from a String, so a `%i[…]` list never
/// matches a string column's value. Answers below are Rails 8.1.4's for
/// the same model and records.
const MODEL: &str = r#"class Widget < ApplicationRecord
  MODES = %w(open approved none).freeze
  KINDS = %i[a b]
  ALIASED = MODES
  LEVELS = [1, 2, 3].freeze

  validates :mode, inclusion: { in: MODES }
  validates :kind, inclusion: { in: KINDS }
  validates :other, inclusion: { in: ALIASED }
  validates_inclusion_of :x, in: MODES
  validates :level, inclusion: { in: LEVELS }
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";

const SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table "widgets", force: :cascade do |t|
    t.string "mode"
    t.string "kind"
    t.string "other"
    t.string "x"
    t.integer "level"
  end
end
"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/widget.rb", MODEL)
}

#[test]
fn inclusion_in_a_list_constant_matches_rails() {
    app()
        .run_ruby(
            r#"def errors_for(**attrs)
  w = Widget.new(**attrs)
  w.valid?
  w.errors.to_a
end
got = [
  errors_for(mode: "open", kind: :a, other: "none", x: "open", level: 1),
  errors_for(mode: "nope", kind: "a", other: "open", x: "approved", level: 3),
  errors_for(mode: "none", kind: :b, other: "x", x: "zzz", level: 7),
]
want = [
  ["Kind is not included in the list"],
  ["Mode is not included in the list", "Kind is not included in the list"],
  ["Kind is not included in the list", "Other is not included in the list", "X is not included in the list", "Level is not included in the list"],
]
raise "errors: #{got.inspect}" unless got == want
puts "inclusion constants passed"
"#,
        )
        .assert_passes();
}

/// `inclusion: { in: 1..MAX_POSITION }`: a range whose endpoint is an
/// Integer constant of the model or Integer arithmetic on one. The
/// numericality `in:` already folded these; the inclusion range read
/// only number literals, so the rule was a reported gap and the call
/// was refused. Answers below are Rails 8.1.4's for the same model and
/// records.
const RANGE_MODEL: &str = r#"class Slot < ApplicationRecord
  MAX_POSITION = 4
  LAST_HOUR = 24
  LIMIT = 3

  validates :position, inclusion: { in: 1..MAX_POSITION }
  validates :hour, inclusion: { in: 0...LAST_HOUR }
  validates :level, inclusion: { in: (LIMIT - 2)..(LIMIT + 1) }, allow_nil: true
end
"#;

const RANGE_SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table "slots", force: :cascade do |t|
    t.integer "position"
    t.integer "hour"
    t.integer "level"
  end
end
"#;

#[test]
fn inclusion_in_a_range_with_constant_endpoints_matches_rails() {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", RANGE_SCHEMA)
        .write("app/models/slot.rb", RANGE_MODEL)
        .run_ruby(
            r#"def errors_for(**attrs)
  s = Slot.new(**attrs)
  s.valid?
  s.errors.to_a
end
got = [
  errors_for(position: 1, hour: 0, level: 1),
  errors_for(position: 4, hour: 23, level: nil),
  errors_for(position: 5, hour: 24, level: 5),
  errors_for(position: 0, hour: -1, level: 0),
]
all = ["Position is not included in the list", "Hour is not included in the list", "Level is not included in the list"]
want = [[], [], all, all]
raise "errors: #{got.inspect}" unless got == want
puts "inclusion constant ranges passed"
"#,
        )
        .assert_passes();
}
