//! `attribute :name, :type` over a column of another type replaces the column's type for `new`, the writers, the row
//! reads and the conditions, while the table keeps its own (roundhouse#1328). Expected values are activerecord
//! 8.1.4's. Shared by `emit_and_run::attribute_column_type` (ruby) and `spinel_toolchain::attribute_column_type`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "app/models/item.rb",
            r##"class Item < ApplicationRecord
  attribute :s_i, :integer
  attribute :s_f, :float
  attribute :s_b, :boolean
  attribute :i_s, :string
  attribute :i_f, :float
  attribute :i_b, :boolean
  attribute :f_s, :string
  attribute :f_i, :integer
  attribute :f_b, :boolean
  attribute :b_s, :string
  attribute :b_i, :integer
  attribute :b_f, :float
  attribute :def_i, :integer
  attribute :def_b, :boolean
  attribute :own_i, :integer, default: 7
  attribute :need_i, :integer

  scope :on, -> { where(s_b: true) }

  def values
    [s_i, s_f, s_b, i_s, i_f, i_b, f_s, f_i, f_b, b_s, b_i, b_f]
  end

  def self.with(value, need)
    new(s_i: value, s_f: value, s_b: value, i_s: value, i_f: value, i_b: value, f_s: value, f_i: value, f_b: value, b_s: value, b_i: value, b_f: value, need_i: need)
  end

  def self.ints
    pluck(:s_i)
  end

  def self.numbered(number)
    where(s_i: number).count
  end

  # Values of another type than the declared one: each casts as Rails casts it.
  def self.cast_conditions
    [where(b_s: true).count, where(s_b: "off").count, where(s_i: "44x").count, exists?(i_s: 8)]
  end

  def doubled
    s_i * 2
  end
end
"##,
        )
        .write("app/models/party.rb", "class Party < ApplicationRecord\n  attribute :level, :integer\nend\n")
        .write("app/models/gala.rb", "class Gala < Party\nend\n")
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "items", force: :cascade do |t|
    t.string "s_i"
    t.string "s_f"
    t.string "s_b"
    t.integer "i_s"
    t.integer "i_f"
    t.integer "i_b"
    t.float "f_s"
    t.float "f_i"
    t.float "f_b"
    t.boolean "b_s"
    t.boolean "b_i"
    t.boolean "b_f"
    t.string "def_i", default: "12abc"
    t.string "def_b", default: "off", null: false
    t.text "own_i"
    t.string "need_i", null: false
  end
  create_table "parties", force: :cascade do |t|
    t.string "type"
    t.string "level"
  end
end
"##,
        )
}

pub const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

def round_trip(label, item, built, stored)
  check("new #{label}", item.values, built)
  item.save!
  check("find #{label}", Item.find(item.id).values, stored)
  item.reload
  check("reload #{label}", item.values, stored)
end

fresh = Item.new
check("new", [fresh.s_i, fresh.b_s, fresh.def_i, fresh.def_b, fresh.own_i, fresh.need_i], [nil, nil, 12, false, 7, nil])
round_trip("text", Item.with("yes", 1), [0, 0.0, true, "yes", 0.0, true, "yes", 0, true, "yes", 0, 0.0], [0, 0.0, true, "yes", 0.0, true, "yes", 0, true, "yes", 0, 0.0])
round_trip("number", Item.with("12", 2), [12, 12.0, true, "12", 12.0, true, "12", 12, true, "12", 12, 12.0], [12, 12.0, true, "12", 12.0, true, "12.0", 12, true, "12", 12, 12.0])
round_trip("off", Item.with("off", 3), [0, 0.0, false, "off", 0.0, false, "off", 0, false, "off", 0, 0.0], [0, 0.0, false, "off", 0.0, false, "off", 0, true, "off", 0, 0.0])
round_trip("blank", Item.with("", 4), [nil, nil, nil, "", nil, nil, "", nil, nil, "", nil, nil], [nil, nil, nil, "", nil, nil, "", nil, nil, "", nil, nil])
round_trip("true", Item.with(true, 5), [1, 1.0, true, "t", 1.0, true, "t", 1, true, "t", 1, 1.0], [1, 1.0, true, "t", 1.0, true, "t", 1, true, "t", 1, 1.0])

item = Item.new(need_i: 6)
item.s_i = "9z"
item.s_b = "f"
item.b_s = "no"
item[:i_s] = 8
check("writers", [item.doubled, item.s_b, item.b_s, item[:i_s]], [18, false, "no", "8"])
item[:s_b] = "off"
check("[]=", item.s_b, false)
item.update!(s_i: "44", s_b: "off", b_s: false)
stored = Item.find(item.id)
check("update!", [stored.s_i, stored.s_b, stored.b_s, stored.def_i, stored.def_b, stored.own_i], [44, false, "f", 12, false, 7])
check("conditions", [Item.numbered(44), Item.where(s_i: "44").count, Item.where(b_s: "no").count, Item.on.count], [1, 1, 0, 3])
check("cast conditions", [Item.cast_conditions, Item.numbered("44x")], [[1, 2, 1, true], 1])
check("cast relation conditions", [Item.where(b_s: true).count, Item.where(s_b: "off").count, Item.where(s_i: ["44x", nil]).count], [1, 2, 2])
check("pluck", Item.ints, [0, 12, 0, nil, 1, 44])
check("relation pluck", Item.where(need_i: [2, 3]).order(:id).pluck(:s_b), [true, false])

Item.where(need_i: 3).update_all(s_b: "on", b_s: true)
written = Item.find_by(need_i: 3)
check("update_all", [written.s_b, written.b_s], [true, "t"])

Db.exec("INSERT INTO items (s_i, s_f, s_b, need_i) VALUES ('12abc', '1.5x', 't', '900')")
raw = Item.find_by(need_i: 900)
check("a row written elsewhere", [raw.s_i, raw.s_f, raw.s_b, raw.i_s], [12, 1.5, true, nil])

outcome = "saved"
begin
  Item.create!
rescue ActiveRecord::NotNullViolation
  outcome = "refused"
end
check("not null", outcome, "refused")

gala = Gala.create!(level: "3")
check("a subclass", [gala.level, Party.find(gala.id).level], [3, 3])
puts "attribute column type passed"
"##;
