//! A Hash in a condition on one of the model's own columns is that column's value, as Rails' `has_column?` makes it:
//! compared with what an `hstore` or a json column stores, never left out. Each answer is native Rails 8.1's.

use super::emit_and_run::{Overlay, empty_app};

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  enable_extension "hstore"

  create_table "rooms", force: :cascade do |t|
    t.string "title"
  end

  create_table "lamps", force: :cascade do |t|
    t.integer "room_id"
    t.string "name"
    t.hstore "options"
    t.json "extra"
  end
end
"#;

const ROOM: &str = r#"class Room < ApplicationRecord
  has_many :lamps

  def self.lit_by_none = Room.joins(:lamps).where(lamps: { options: {} }).count

  def self.lit_by_red = Room.joins(:lamps).where(lamps: { options: { "color" => "red" } }).count

  def self.lit_by_no_one = Room.joins(:lamps).where(lamps: { name: [] }).count

  def self.lit_with_tags = Room.joins(:lamps).where(lamps: { extra: { "tags" => [] } }).count

  def like_red
    @options = { "color" => "red" }
    [Lamp.where(options: @options).count, Lamp.find_by(options: @options)&.name]
  end
end
"#;

const LAMP: &str = r#"class Lamp < ApplicationRecord
  belongs_to :room, optional: true
  validates :options, uniqueness: true, allow_nil: true

  def self.with(value) = Lamp.where(options: value).order(:id).pluck(:name)

  def self.without(value) = Lamp.where.not(options: value).order(:id).pluck(:name)

  def self.either(one, other) = Lamp.where(options: [one, other]).order(:id).pluck(:name)

  def self.with_extra(value) = Lamp.where(extra: value).order(:id).pluck(:name)

  def self.without_extra(value) = Lamp.where.not(extra: value).order(:id).pluck(:name)

  def self.named_with(name, value) = Lamp.where(name: name).exists?(options: value)

  def self.any_with?(value) = Lamp.exists?(options: value)

  def self.one_with(value) = Lamp.find_by(options: value)

  def self.made_with(value) = Lamp.find_or_create_by!(options: value)

  def self.own_table(value) = Lamp.where(lamps: { options: value }).order(:id).pluck(:name)

  def self.in_room(title) = Lamp.joins(:room).where(rooms: { title: title }).order(:id).pluck(:name)

  def self.rename_with(value, name) = Lamp.where(options: value).update_all(name: name)

  def self.delete_with(value) = Lamp.delete_by(options: value)
end
"#;

fn lamps() -> Overlay {
    empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/room.rb", ROOM)
        .write("app/models/lamp.rb", LAMP)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

const PROBE: &str = r##"room = Room.create!(title: "attic")
Lamp.create!(name: "red", room_id: room.id, options: { "color" => "red" }, extra: { "tags" => [] })
Lamp.create!(name: "bare", options: {}, extra: {})
Lamp.create!(name: "unset")
got = [Lamp.with({ "color" => "red" }), Lamp.with({ color: :red }), Lamp.with({ "color" => "blue" }), Lamp.with({})]
raise "where: #{got.inspect}" unless got == [["red"], ["red"], [], ["bare"]]
got = [Lamp.without({ "color" => "red" }), Lamp.without({})]
raise "not: #{got.inspect}" unless got == [["bare"], ["red"]]
got = [Lamp.either({ "color" => "red" }, {}), Lamp.either({}, nil)]
raise "list: #{got.inspect}" unless got == [["red", "bare"], ["bare", "unset"]]
got = [Lamp.with_extra({ "tags" => [] }), Lamp.with_extra({}), Lamp.without_extra({ "tags" => [] })]
raise "json: #{got.inspect}" unless got == [["red"], ["bare"], ["bare"]]
got = [Lamp.named_with("red", {}), Lamp.named_with("bare", {}), Lamp.any_with?({ "color" => "red" }), Lamp.any_with?({ "on" => "1" })]
raise "exists: #{got.inspect}" unless got == [false, true, true, false]
found = Lamp.one_with({})
raise "find_by: #{found.inspect}" unless !found.nil? && found.name == "bare"
raise "find_by none" unless Lamp.one_with({ "on" => "1" }).nil?
got = [Lamp.own_table({ "color" => "red" }), Lamp.own_table({}), Lamp.in_room("attic"), Lamp.in_room("cellar")]
raise "tables: #{got.inspect}" unless got == [["red"], ["bare"], ["red"], []]
got = [Room.lit_by_none, Room.lit_by_red, Room.lit_with_tags, Room.lit_by_no_one]
raise "joined: #{got.inspect}" unless got == [0, 1, 1, 0]
raise "ivar: #{room.like_red.inspect}" unless room.like_red == [1, "red"]
got = [Lamp.new(options: { "color" => "red" }).valid?, Lamp.new(options: {}).valid?, Lamp.new(options: { "on" => 1 }).valid?, Lamp.new.valid?]
raise "unique: #{got.inspect}" unless got == [false, false, true, true]
made = Lamp.made_with({ "on" => 1 })
raise "made: #{made.options.inspect}" unless made.options == { "on" => "1" }
raise "made twice" unless Lamp.made_with({ "on" => 1 }).id == made.id && Lamp.count == 4
raise "update_all" unless Lamp.rename_with({}, "renamed") == 1 && Lamp.where(name: "renamed").count == 1
raise "delete_by" unless Lamp.delete_with({}) == 1 && Lamp.count == 3
"##;

#[test]
fn a_hash_condition_is_the_columns_value() {
    lamps().run_ruby(PROBE).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_hash_condition_is_the_columns_value_on_spinel() {
    lamps().run_spinel_with_db(PROBE).assert_passes();
}

/// A text column stores no Hash to compare one with: the condition is an error, not every row.
#[test]
fn a_hash_on_a_text_column_raises_as_in_rails() {
    lamps()
        .run_ruby(
            r##"Lamp.create!(name: "kept")
[{}, { "a" => 1 }, [{}]].each do |value|
  raised = begin
    Lamp.where(name: value).delete_all
    false
  rescue TypeError
    true
  end
  raise "ran: #{value.inspect}" unless raised && Lamp.count == 1
end
"##,
        )
        .assert_passes();
}

/// What a new record takes from its relation, and conditions replaced, taken out and combined.
#[test]
fn a_hash_condition_is_scoped_and_replaced_by_its_column() {
    lamps()
        .run_ruby(
            r##"red = Lamp.create!(name: "red", options: { "color" => "red" })
bare = Lamp.create!(name: "bare", options: {})
blue = Lamp.where(options: { color: "blue" })
got = [blue.new.options, Lamp.where(options: [{ "a" => 1 }]).new.options, Lamp.where.not(options: { "a" => 1 }).new.options]
raise "new: #{got.inspect}" unless got == [{ "color" => "blue" }, { "a" => "1" }, nil]
got = [blue.rewhere(options: {}).ids, blue.unscope(where: :options).ids, blue.merge(Lamp.where(options: { color: "red" })).ids]
raise "replaced: #{got.inspect}" unless got == [[bare.id], [red.id, bare.id], [red.id]]
got = [blue.or(Lamp.where(options: {})).ids, Lamp.in_order_of(:options, [{}, { "color" => "red" }]).ids]
raise "combined: #{got.inspect}" unless got == [[bare.id], [bare.id, red.id]]
"##,
        )
        .assert_passes();
}

const SHOP: &str = r#"class Shop < ApplicationRecord
  has_many :lamps

  def self.lit_red
    conditions = { "options" => { "color" => "red" }, "rooms" => { "title" => "attic" } }
    Shop.joins(lamps: :room).where(lamps: conditions).count
  end

  def self.lit_no_tags = Shop.joins(lamps: :room).where(lamps: { rooms: { tags: {} } }).count

  def self.lit_no_room = Shop.joins(lamps: :room).where(lamps: { room_id: {} }).count

  def self.red_in(title) = Shop.joins(lamps: :room).where(lamps: { options: { color: "red" }, rooms: { title: title } }).count

  def self.not_red_in(title) = Shop.joins(lamps: :room).where.not(lamps: { options: { color: "red" }, rooms: { title: title } }).count

  def self.named_in(name, title) = Shop.joins(lamps: :room).where(lamps: { name: name, rooms: { title: title } }).count

  def self.in_no_room = Shop.joins(lamps: :room).where(lamps: { rooms: {} }).count

  def self.by_room_tags = Shop.joins(lamps: :room).where(rooms: { tags: {} }).count
end
"#;

fn shops() -> Overlay {
    lamps()
        .write(
            "db/schema.rb",
            &SCHEMA
                .replace("    t.integer \"room_id\"\n", "    t.integer \"room_id\"\n    t.integer \"shop_id\"\n")
                .replace("    t.string \"title\"\n", "    t.string \"title\"\n    t.hstore \"tags\"\n")
                .replace("  create_table \"lamps\"", "  create_table \"shops\", force: :cascade do |t|\n    t.string \"city\"\n  end\n\n  create_table \"lamps\""),
        )
        .write("app/models/shop.rb", SHOP)
}

/// No conditions on a table a key names (`rooms: {}`, and `"lamps.options" => {}`, whose key is a table's name too)
/// match no row, Rails' `1=0`; an empty Hash given as the conditions themselves is left out.
#[test]
fn no_conditions_on_a_table_match_no_row() {
    lamps()
        .run_ruby(
            r##"room = Room.create!(title: "attic")
Lamp.create!(name: "red", room_id: room.id, options: { "color" => "red" })
Lamp.create!(name: "bare", options: {})
[{ rooms: {} }, { "rooms" => {} }, { lamps: {} }, { "lamps.options" => {} }, { "lamps.extra" => {} }, { name: "red", rooms: {} }, { lamps: { rooms: {} } }].each do |none|
  rows = Lamp.left_outer_joins(:room)
  got = [rows.where(none).pluck(:name), rows.exists?(none), rows.find_by(none), Lamp.where(none).update_all(name: "lost"), Lamp.delete_by(none)]
  raise "#{none}: #{got.inspect}" unless got == [[], false, nil, 0, 0]
  got = [Lamp.where.not(none).count, Lamp.where(name: "bare").or(Lamp.where(none)).count, Lamp.where(none).or(Lamp.where(name: "bare")).count]
  raise "#{none} combined: #{got.inspect}" unless got == [2, 1, 1]
  got = [Lamp.where(name: "red").merge(Lamp.where(none)).count, Lamp.where(name: "red").rewhere(none).count, Lamp.where(none).unscope(where: [:options, :lamps, :rooms]).count]
  raise "#{none} replaced: #{got.inspect}" unless got == [0, 0, 0]
end
got = [Lamp.where({}).count, Lamp.where.not({}).count, Lamp.exists?({}), Lamp.where(name: "red").rewhere({}).count]
raise "no conditions: #{got.inspect}" unless got == [2, 2, true, 0]
raised = begin
  Lamp.where("lamps.options" => { "color" => "red" }).count
rescue ActiveRecord::StatementInvalid
  "raised"
end
raise "a table of a column's name: #{raised.inspect}" unless raised == "raised"
got = [Lamp.where("lamps.options" => {}).new.options, Lamp.where(lamps: { name: "q" }).new.name]
raise "new: #{got.inspect}" unless got == [nil, "q"]
"##,
        )
        .assert_passes();
}

/// An integer column casts a Hash to nil: alone it is `= NULL`, and it leaves an `IN` list.
#[test]
fn a_hash_on_an_integer_column_is_nil() {
    lamps()
        .run_ruby(
            r##"Lamp.create!(name: "one", room_id: 1)
Lamp.create!(name: "two", room_id: 2)
Lamp.create!(name: "none")
with = ->(value) { Lamp.where(room_id: value).order(:id).pluck(:name) }
without = ->(value) { Lamp.where.not(room_id: value).order(:id).pluck(:name) }
[
  [{}, [], []], [[{}], [], []], [[{}, { "a" => 1 }], [], []], [[{}, 1], ["one"], ["two"]], [[{}, "1"], ["one"], ["two"]],
  [[{}, nil], ["none"], []], [[{}, 1, nil], ["one", "none"], ["two"]], [[{}, 2..3], ["two"], []], [[{}, 1, 3..4], ["one"], ["two"]]
].each do |value, matched, others|
  got = [with.call(value), without.call(value)]
  raise "#{value.inspect}: #{got.inspect}" unless got == [matched, others]
end
"##,
        )
        .assert_passes();
}

/// An enum over an integer column reads the nil a Hash casts to as `IS NULL`; one over a string column has no text for it.
#[test]
fn a_hash_on_an_integer_enum_is_null() {
    lamps()
        .write("db/schema.rb", &SCHEMA.replace("    t.integer \"room_id\"\n", "    t.integer \"room_id\"\n    t.integer \"status\"\n    t.string \"mood\"\n"))
        .write("app/models/lamp.rb", "class Lamp < ApplicationRecord\n  enum :status, { off: 0, on: 1 }\n  enum :mood, { calm: \"c\", bright: \"b\" }\nend\n")
        .run_ruby(
            r##"room = Room.create!(id: 1)
Lamp.create!(name: "off", status: :off, mood: :calm)
Lamp.create!(name: "on", status: :on, mood: :bright)
Lamp.create!(name: "none")
with = ->(value) { Lamp.where(status: value).order(:id).pluck(:name) }
without = ->(value) { Lamp.where.not(status: value).order(:id).pluck(:name) }
[
  [{}, ["none"], ["off", "on"]], [{ "a" => 1 }, ["none"], ["off", "on"]], [[{}], ["none"], ["off", "on"]], [[{}, {}], [], []],
  [[nil, {}], ["none"], ["off", "on"]], [[{}, 1], ["on"], ["off"]], [[{}, :off, "on"], ["off", "on"], []],
  [[{}, room], ["on"], ["off"]], [[{}, Room.new], ["none"], ["off", "on"]]
].each do |value, matched, others|
  got = [with.call(value), without.call(value)]
  raise "#{value.inspect}: #{got.inspect}" unless got == [matched, others]
end
raise "new: #{Lamp.where(status: {}).new.status.inspect}" unless Lamp.where(status: {}).new.status.nil?
[{ "a" => 1 }, [{ "a" => 1 }]].each do |value|
  raised = begin
    Lamp.where(status: value).create!
    false
  rescue ArgumentError
    true
  end
  raise "a record of #{value.inspect}" unless raised && Lamp.count == 3
end
[{}, [{}, "calm"]].each do |value|
  raised = begin
    Lamp.where(mood: value).count
    false
  rescue TypeError
    true
  end
  raise "a string enum: #{value.inspect}" unless raised
end
"##,
        )
        .assert_passes();
}

/// `attribute :code, :integer` over a text column is no enum: a Hash is `= NULL` there, and leaves an `IN` list.
#[test]
fn a_hash_on_a_declared_integer_is_nil() {
    lamps()
        .write("db/schema.rb", &SCHEMA.replace("    t.integer \"room_id\"\n", "    t.integer \"room_id\"\n    t.string \"code\"\n"))
        .write("app/models/lamp.rb", "class Lamp < ApplicationRecord\n  attribute :code, :integer\nend\n")
        .run_ruby(
            r##"room = Room.create!(id: 5)
Lamp.create!(name: "five", code: 5)
Lamp.create!(name: "six", code: 6)
Lamp.create!(name: "none")
with = ->(value) { Lamp.where(code: value).order(:id).pluck(:name) }
without = ->(value) { Lamp.where.not(code: value).order(:id).pluck(:name) }
[
  [{}, [], []], [{ "a" => 1 }, [], []], [[{}], [], []], [[{}, {}], [], []], [[nil, {}], ["none"], []], [[{}, 5], ["five"], ["six"]],
  [[{}, room], ["five"], ["six"]], [[{}, room, 6], ["five", "six"], []], [[{}, Room.new], ["none"], []]
].each do |value, matched, others|
  got = [with.call(value), without.call(value)]
  raise "#{value.inspect}: #{got.inspect}" unless got == [matched, others]
end
raise "new" unless Lamp.where(code: {}).new.code.nil?
"##,
        )
        .assert_passes();
}

/// What a bulk write is given, or takes from its relation's conditions, is cast as the conditions are.
#[test]
fn a_bulk_write_of_a_hash_to_an_integer_is_null() {
    lamps()
        .write("db/schema.rb", &SCHEMA.replace("    t.integer \"room_id\"\n", "    t.integer \"room_id\"\n    t.integer \"status\"\n    t.string \"code\"\n"))
        .write("app/models/lamp.rb", "class Lamp < ApplicationRecord\n  enum :status, { off: 0, on: 1 }\n  attribute :code, :integer\nend\n")
        .run_ruby(
            r##"[:status, :code].each do |column|
  [{}, { "a" => 1 }].each do |value|
    {
      "insert_all on a relation" => -> { Lamp.where(column => value).insert_all([{ name: "x" }]) },
      "insert_all in a list" => -> { Lamp.where(column => [value]).insert_all([{ name: "x" }]) },
      "upsert_all on a relation" => -> { Lamp.where(column => value).upsert_all([{ id: 1, name: "x" }]) },
      "insert_all" => -> { Lamp.insert_all([{ name: "x", column => value }]) },
      "update_all" => -> { Lamp.create!(name: "x", column => 1) && Lamp.update_all(column => value) }
    }.each do |written, write|
      Lamp.delete_all
      write.call
      got = Lamp.where("#{column} IS NULL").pluck(:name)
      raise "#{written} #{column} #{value}: #{got.inspect}" unless got == ["x"]
    end
  end
end
"##,
        )
        .assert_passes();
}

/// Beside a column's own Hash, one under another name is conditions on a further table.
#[test]
fn conditions_on_a_further_table_stand_beside_a_columns_hash() {
    shops()
        .run_ruby(
            r##"room = Room.create!(title: "attic", tags: {})
shop = Shop.create!(city: "Brno")
Lamp.create!(name: "red", shop_id: shop.id, room_id: room.id, options: { "color" => "red" })
got = [Shop.red_in("attic"), Shop.red_in("cellar"), Shop.not_red_in("attic"), Shop.not_red_in("cellar")]
raise "beside a Hash: #{got.inspect}" unless got == [1, 0, 0, 1]
got = [Shop.named_in("red", "attic"), Shop.named_in("blue", "attic"), Shop.in_no_room]
raise "beside a name: #{got.inspect}" unless got == [1, 0, 0]
got = [Shop.lit_red, Shop.lit_no_tags, Shop.lit_no_room]
raise "given: #{got.inspect}" unless got == [1, 1, 0]
titled = Shop.joins(lamps: :room).where(lamps: { rooms: { title: "cellar", id: room.id } })
raise "unscope: #{titled.to_sql}" unless titled.count == 0 && titled.unscope(where: :title).count == 1
# (Rails knows the column by the model of the join; here only an association of the model's own tells it)
raised = begin
  Shop.by_room_tags
rescue NotImplementedError
  "raised"
end
raise "a joined table's Hash: #{raised.inspect}" unless raised == "raised"
"##,
        )
        .assert_passes();
}

const ALIASED: &str = r#"class Lamp < ApplicationRecord
  belongs_to :room, optional: true
  alias_attribute :settings, :options
  alias_attribute :more, :extra
  alias_attribute :label, :name

  def self.with(value) = Lamp.where(settings: value).order(:id).pluck(:name)

  def self.given(conditions) = Lamp.where(conditions).order(:id).pluck(:name)

  def self.bare = Lamp.where(settings: {}).pluck(:name)

  def self.red = Lamp.where("settings" => { "color" => "red" }).pluck(:name)

  def self.not_red = Lamp.where.not(settings: { "color" => "red" }).pluck(:name)

  def self.with_more = Lamp.where(more: { "a" => 1 }).pluck(:name)

  def self.any_red? = Lamp.exists?(settings: { "color" => "red" })

  def self.first_red = Lamp.find_by(settings: { "color" => "red" })&.name

  def self.labelled = Lamp.where(label: {}).count

  def self.own_table = Lamp.where(lamps: { settings: {} }).count

  def self.delete_labelled = Lamp.delete_by(label: {})

  def self.delete_bare = Lamp.delete_by(settings: {})

  def self.delete_without_more = Lamp.delete_by(more: {})
end
"#;

const ALIASING_ROOM: &str = r#"class Room < ApplicationRecord
  has_many :lamps

  def self.lit_by_none = Room.joins(:lamps).where(lamps: { settings: {} }).count
end
"#;

/// A Hash under an `alias_attribute` name is its column's value. Nested under a table's, Rails looks for a column of the
/// alias's own name, finds none, and reads conditions on a table.
#[test]
fn a_hash_under_an_alias_is_the_columns_value() {
    lamps()
        .write("app/models/lamp.rb", ALIASED)
        .write("app/models/room.rb", ALIASING_ROOM)
        .run_ruby(
            r##"room = Room.create!(title: "attic")
Lamp.create!(name: "red", options: { "color" => "red" }, extra: { "a" => 1 })
Lamp.create!(name: "bare", room_id: room.id, options: {}, extra: { "b" => 1 })
Lamp.create!(name: "plain", extra: {})
got = [Lamp.bare, Lamp.red, Lamp.not_red, Lamp.with_more, Lamp.any_red?, Lamp.first_red]
raise "written: #{got.inspect}" unless got == [["bare"], ["red"], ["bare"], ["red"], true, "red"]
got = [Lamp.with({}), Lamp.with({ "color" => "red" }), Lamp.given({ settings: {} }), Lamp.given({ settings: { "color" => "red" }, label: "red" })]
raise "given: #{got.inspect}" unless got == [["bare"], ["red"], ["bare"], ["red"]]
raise "nested: #{[Lamp.own_table, Room.lit_by_none].inspect}" unless [Lamp.own_table, Room.lit_by_none] == [0, 0]
got = [{ settings: {} }, { settings: { "a" => 1 } }, { options: { "a" => 1 } }].map { |held| Lamp.where(lamps: held).new.options }
raise "new under a table: #{got.inspect}" unless got == [nil, nil, { "a" => "1" }]
raise "new: #{Lamp.where(settings: {}).new.options.inspect}" unless Lamp.where(settings: {}).new.options == {}
[-> { Lamp.labelled }, -> { Lamp.delete_labelled }].each do |text|
  raised = begin
    text.call
    false
  rescue TypeError
    true
  end
  raise "a text column's" unless raised && Lamp.count == 3
end
got = [Lamp.delete_bare, Lamp.order(:id).pluck(:name), Lamp.delete_without_more, Lamp.pluck(:name)]
raise "delete_by: #{got.inspect}" unless got == [1, ["red", "plain"], 1, ["red"]]
"##,
        )
        .assert_passes();
}
