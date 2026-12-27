//! `errors.add(:label, why)` where `why` is known only when the validation runs. The answers are Rails 8.1.4.1's.

use super::emit_and_run::real_blog;

const MODEL: &str = r####"class Bin < ApplicationRecord
  attr_accessor :why, :on_base
  validate :judge

  def judge
    if on_base
      errors.add(:base, why)
    else
      errors.add(:label, why)
    end
  end
end
"####;

const LOCALE: &str = r####"en:
  activerecord:
    errors:
      messages:
        odd: is odd
      models:
        bin:
          attributes:
            label:
              own_attr: needs a name
            base:
              own_attr: The bin is odd
"####;

const SCRIPT: &str = r####"out = []
[:blank, :taken, :odd, :own_attr, "text", "%{count} x"].each do |why|
  [false, true].each do |on_base|
    bin = Bin.new(label: "n")
    bin.why = why
    bin.on_base = on_base
    out << [bin.valid?, bin.errors.full_messages, bin.errors.added?(on_base ? :base : :label, why)]
  end
end
want = [
  [false, ["Label can't be blank"], true],
  [false, ["can't be blank"], true],
  [false, ["Label has already been taken"], true],
  [false, ["has already been taken"], true],
  [false, ["Label is odd"], true],
  [false, ["is odd"], true],
  [false, ["Label needs a name"], true],
  [false, ["The bin is odd"], true],
  [false, ["Label text"], true],
  [false, ["text"], true],
  [false, ["Label %{count} x"], true],
  [false, ["%{count} x"], true],
]
raise out.inspect unless out == want
puts "HELD_SYMBOL_OK"
"####;

#[test]
fn a_symbol_held_in_a_variable_finds_the_message_rails_does() {
    let run = real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"bins\", force: :cascade do |t|\n    t.string \"label\"\n  end\n\n  create_table \"articles\"",
        )
        .write("app/models/bin.rb", MODEL)
        .write("config/locales/bins.en.yml", LOCALE)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("HELD_SYMBOL_OK"), "{}", run.stdout);
}

#[test]
fn a_held_message_is_written_in_the_locales_format() {
    let run = real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"bins\", force: :cascade do |t|\n    t.string \"label\"\n  end\n\n  create_table \"articles\"",
        )
        .write("app/models/bin.rb", MODEL)
        .write("config/locales/format.en.yml", "en:\n  errors:\n    format: \"%{attribute}: %{message}\"\n")
        .run_ruby(
            r##"
said = [:blank, "text"].map { |why| Bin.new(label: "n").tap { |bin| bin.why = why; bin.valid? }.errors.full_messages }
raise said.inspect unless said == [["Label: can't be blank"], ["Label: text"]]
puts "FORMAT_OK"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("FORMAT_OK"), "{}", run.stdout);
}
