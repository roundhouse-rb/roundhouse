//! Records over an `hstore` column beside the reads and writes of `hstore_column.rs`: a copy's value, a simple
//! projection, an app's own writer, an accessor's first write and `deep_merge`. A json column stands beside it where
//! both take the same path. Each answer is native Rails 8.1's.

use super::emit_and_run::{Overlay, empty_app};
use roundhouse::project::BuildTarget;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  enable_extension "hstore"

  create_table "lamps", force: :cascade do |t|
    t.string "name"
    t.hstore "options"
    t.json "extra"
  end

  create_table "shades", force: :cascade do |t|
    t.string "name"
    t.hstore "options"
    t.json "extra"
  end
end
"#;

/// The projections are the model's: the script is run as it is, and only the app's own calls are lowered.
const LAMP: &str = r#"class Lamp < ApplicationRecord
  store_accessor :options, :color, :level
  store_accessor :extra, :watts

  validates :color, inclusion: { in: %w[red blue] }, allow_nil: true
  validates :level, numericality: { greater_than: 0 }, allow_nil: true
  validates :watts, numericality: { only_integer: true }, allow_nil: true

  def self.all_options = Lamp.pluck(:options)

  def self.options_named(name) = Lamp.where(name: name).pluck(:options)

  def self.option_counts = Lamp.group(:options).count

  def merge_level(level)
    update!(options: options.deep_merge(level: level))
  end
end
"#;

const SHADE: &str = r#"class Shade < ApplicationRecord
  def options=(value)
    super(value.transform_values { |held| held.to_s.upcase })
  end

  def extra=(value)
    super(value.merge("seen" => true))
  end
end
"#;

fn app(lamp: &str) -> Overlay {
    empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/lamp.rb", lamp)
        .write("app/models/shade.rb", SHADE)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

const PROBE: &str = r##"made = Lamp.create!(name: "a", options: { "color" => "red" }, extra: { "k" => 0 })
source = Lamp.find(made.id)
source.options["level"] = "1"
source.extra["k"] = 1
copy = source.dup
copy.options["color"] = "blue"
copy.extra["k"] = 2
source.update!(name: "renamed")
copy.save!
got = [Lamp.find(made.id).options, Lamp.find(copy.id).options]
raise "dup: #{got.inspect}" unless got == [{ "color" => "red", "level" => "1" }, { "color" => "blue", "level" => "1" }]
got = [Lamp.find(made.id).extra["k"], Lamp.find(copy.id).extra["k"]]
raise "dup of json: #{got.inspect}" unless got == [1, 2]
raise "dup before a read" unless Lamp.find(made.id).dup.options == { "color" => "red", "level" => "1" }

got = Lamp.options_named("renamed")
raise "pluck: #{got.inspect}" unless got == [{ "color" => "red", "level" => "1" }]
got = Lamp.all_options.map { |options| options["color"] }
raise "pluck of all: #{got.inspect}" unless got == ["red", "blue"]

lamp = Lamp.new(color: :red)
raise "first write: #{lamp.color.inspect} #{lamp.options.inspect}" unless lamp.valid? && lamp.options == { "color" => "red" }
lamp = Lamp.new(level: 5)
raise "first level: #{lamp.level.inspect}" unless lamp.level == "5"
lamp = Lamp.new
lamp.color = nil
raise "nil written: #{lamp.options.inspect}" unless lamp.options == {}
lamp.color = "blue"
raise "second write: #{lamp.options.inspect}" unless lamp.options == { "color" => "blue" }
got = [2, "2", " 1.5 ", 0, "x", ""].map { |level| Lamp.new(level: level).valid? }
raise "numericality: #{got.inspect}" unless got == [true, true, true, false, false, false]
got = [2, "2", "2.0", "x"].map { |watts| Lamp.new(watts: watts).valid? }
raise "numericality of json: #{got.inspect}" unless got == [true, true, false, false]

shade = Shade.new(name: "s")
raise "own writer, not given: #{shade.options.inspect} #{shade.extra.inspect}" unless shade.options.nil? && shade.extra.nil?
shade = Shade.create!(options: { "a" => "x" }, extra: { "b" => 1 })
shade = Shade.find(shade.id)
raise "own writer: #{shade.options.inspect} #{shade.extra.inspect}" unless shade.options == { "a" => "X" } && shade.extra == { "b" => 1, "seen" => true }

source = Lamp.find(made.id)
source.merge_level(2)
raise "deep_merge: #{source.options.inspect}" unless Lamp.find(made.id).options == { "color" => "red", "level" => "2" }
"##;

/// A Hash with Hash keys, on the ruby family. The third row's `{}` is what the validation's read of `color` made it.
const GROUPS: &str = r##"Lamp.create!(options: { "color" => "red" })
Lamp.create!(options: { "color" => "red" })
Lamp.create!
got = Lamp.option_counts
raise "group: #{got.inspect}" unless got == { { "color" => "red" } => 2, {} => 1 }
"##;

/// Rails casts what a record or a bulk write is given: of a Hash's `"a"` and `:a` the last is written, where PostgreSQL
/// keeps the first of a text's two pairs.
const TWICE: &str = r##"two = { "a" => "1", a: "2" }
Lamp.create!(options: two)
Lamp.create!(name: "u").update!(options: two)
Lamp.create!(name: "i").tap { |lamp| lamp[:options] = two }.save!
Lamp.insert_all([{ name: "b", options: two }])
Lamp.create!(name: "all")
Lamp.where(name: "all").update_all(options: two)
got = ActiveRecord::Base.connection.select_values("SELECT options FROM lamps")
raise "written: #{got.inspect}" unless got == ["\"a\"=>\"2\""] * 5
nil_key = begin
  Lamp.new(options: { nil => 1 }).options
rescue ArgumentError
  :refused
end
raise "nil key: #{nil_key.inspect}" unless nil_key == :refused
"##;

#[test]
fn an_hstore_value_is_its_own_records() {
    app(LAMP).run_ruby(PROBE).assert_passes();
    app(LAMP).run_ruby(GROUPS).assert_passes();
    app("class Lamp < ApplicationRecord\nend\n").run_ruby(TWICE).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_hstore_value_is_its_own_records_on_spinel() {
    app(LAMP).run_spinel_with_db(PROBE).assert_passes();
}

/// Spinel holds no Hash of String and Symbol keys, so the merge is refused there as a json column's is. CRuby's tree has
/// `Hash#deep_merge`.
#[test]
fn a_deep_merge_of_other_keys_not_written_back_is_an_error() {
    let lamp = "class Lamp < ApplicationRecord\n  def merged = options.deep_merge(level: 1)\n\n  def shown = merged.size\nend\n";
    let (_, errors) = app(lamp).emit(BuildTarget::Spinel);
    assert!(errors.iter().any(|e| e.contains("decoded JSON value")), "{errors:#?}");
    let (_, errors) = app(lamp).emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
}

const CHECKED_SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  enable_extension "hstore"

  create_table "lamps", force: :cascade do |t|
    t.string "name"
    t.hstore "options"
    t.jsonb "extra"
  end
end
"#;

const CHECKED: &str = r#"class Lamp < ApplicationRecord
  validates :name, uniqueness: { scope: :options }
  validates :extra, format: { with: /\Aok\z/ }, allow_blank: true
  validates :options, uniqueness: { scope: :name, allow_blank: true }

  def lit = options?

  def more = extra?

  def self.all_extra = Lamp.order(:id).pluck(:extra)
end
"#;

/// Each question is the reader's value's: a change made in place counts, and an empty Hash or Array is blank.
const CHECKS: &str = r##"one = Lamp.create!(name: "a", options: { "k" => "1" })
Lamp.create!(name: "a", options: { "k" => "2" })
one = Lamp.find(one.id)
raise "scope" unless one.valid?
one.options["k"] = "2"
raise "scope, in place" if one.valid?
one.options["k"] = "3"
raise "scope, another" unless one.valid?

got = [{}, { "k" => 1 }].map { |extra| Lamp.new(name: "b", extra: extra).valid? }
got << Lamp.new(name: "b", extra: []).valid?
raise "blank: #{got.inspect}" unless got == [true, false, true]
Lamp.create!(name: "c", options: {})
taken = Lamp.new(name: "c", options: {})
taken.valid?
raise "allow_blank" unless taken.errors.size == 1

lamp = Lamp.new(options: {})
raise "empty" if lamp.lit || Lamp.new.lit
lamp.options["a"] = nil
raise "filled in place" unless lamp.lit
lamp.options.clear
raise "emptied in place" if lamp.lit
got = [Lamp.new(extra: {}).more, Lamp.new(extra: []).more, Lamp.new(extra: false).more, Lamp.new(extra: 0).more, Lamp.new(extra: " ").more]
raise "json, absent: #{got.inspect}" if got.include?(true)
got = [Lamp.new(extra: { "a" => 1 }).more, Lamp.new(extra: [1]).more, Lamp.new(extra: true).more, Lamp.new(extra: 1).more, Lamp.new(extra: "0").more]
raise "json, present: #{got.inspect}" if got.include?(false)

Lamp.delete_all
Lamp.create!(name: "d", extra: [])
raise "pluck of jsonb: #{Lamp.all_extra.inspect}" unless Lamp.all_extra == [[]]
"##;

fn checked() -> Overlay {
    app(CHECKED).write("db/schema.rb", CHECKED_SCHEMA).remove("app/models/shade.rb")
}

#[test]
fn a_check_or_a_predicate_asks_the_value_as_it_stands() {
    checked().run_ruby(CHECKS).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_check_or_a_predicate_asks_the_value_as_it_stands_on_spinel() {
    checked().run_spinel_with_db(CHECKS).assert_passes();
}

/// Rails marks the options in `Array(value)`, which for a Hash is its pairs.
#[test]
fn a_multiple_select_marks_no_option_of_a_hash() {
    app("class Lamp < ApplicationRecord\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :lamps, only: [:edit, :update]\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write(
            "app/controllers/lamps_controller.rb",
            "class LampsController < ApplicationController\n  def edit\n    @lamp = Lamp.find(params[:id])\n  end\nend\n",
        )
        .write(
            "app/views/lamps/edit.html.erb",
            "<%= form_with(model: @lamp) do |f| %>\n  <%= f.select :options, [\"red\", \"blue\"], {}, multiple: true %>\n<% end %>\n",
        )
        .write("test/test_helper.rb", "ENV[\"RAILS_ENV\"] ||= \"test\"\nrequire_relative \"../config/environment\"\nrequire \"rails/test_help\"\n")
        .write(
            "test/controllers/lamps_controller_test.rb",
            r##"require "test_helper"

class LampsControllerTest < ActionDispatch::IntegrationTest
  test "the options of a multiple select" do
    [{ "red" => "1" }, {}, nil].each do |options|
      get edit_lamp_url(Lamp.create!(options: options))
      assert_response :success
      assert_select "select option", 2
      assert_select "select option[selected]", 0
    end
  end
end
"##,
        )
        .run_test("test/controllers/lamps_controller_test.rb")
        .assert_passes();
}

/// Rails gives a coder the Hash and writes the Hash it dumps; the stdlib's coders dump text, which raises there.
#[test]
fn a_coder_over_an_hstore_column_is_an_error() {
    for (declared, named) in [
        ("serialize :options, coder: Loud", "`serialize :options` through `Loud`"),
        ("serialize :options, coder: JSON", "`serialize :options` through `JSON`"),
        ("serialize :options, coder: YAML, type: Hash", "`serialize :options` through `YAML`"),
        ("store :options, accessors: [:color], coder: JSON", "`store :options` through `JSON`"),
    ] {
        let lamp = format!("class Lamp < ApplicationRecord\n  {declared}\nend\n");
        for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
            let loud = "module Loud\n  def self.load(value) = value\n\n  def self.dump(value) = value\nend\n";
            let (_, errors) = app(&lamp).write("app/models/loud.rb", loud).emit(target);
            assert!(errors.iter().any(|e| e.contains(named) && e.contains("`Lamp`")), "{target:?}, {declared}: {errors:#?}");
        }
    }
}
