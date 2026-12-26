//! A NOT NULL column with no default is nil on a new record, and a save that never assigned it, or that assigns nil,
//! is `ActiveRecord::NotNullViolation` and writes no row (roundhouse#1559). Expected values are activerecord 8.1.4's.
//! Shared by `emit_and_run::unassigned_not_null` (ruby) and `spinel_toolchain::unassigned_not_null`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "app/models/gadget.rb",
            r##"class Gadget < ApplicationRecord
  enum :status, { low: 0, high: 1 }

  def unset
    [code.nil?, code.blank?, code.present?, quantity.nil?, ratio.nil?, flag.nil?, day.nil?, at.nil?, status.nil?]
  end

  def label
    code.blank? ? "none" : code.upcase
  end
end
"##,
        )
        .write("app/models/shelf.rb", "class Shelf < ApplicationRecord\n  has_many :books\nend\n")
        .write("app/models/book.rb", "class Book < ApplicationRecord\n  belongs_to :shelf, optional: true\nend\n")
        .write(
            "app/models/checked.rb",
            r##"class Checked < ApplicationRecord
  self.table_name = "checked"
  validates :name, presence: true, length: { minimum: 2 }
  validates :count, numericality: true
  validates :rank, presence: true
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "gadgets", force: :cascade do |t|
    t.string "name"
    t.string "code", null: false
    t.integer "quantity", null: false
    t.float "ratio", null: false
    t.boolean "flag", null: false
    t.date "day", null: false
    t.datetime "at", null: false
    t.integer "status", null: false
    t.string "note", default: "", null: false
    t.integer "stock", default: 3, null: false
    t.timestamps
  end
  create_table "shelves", force: :cascade do |t|
    t.string "title", null: false
  end
  create_table "books", force: :cascade do |t|
    t.integer "shelf_id", null: false
    t.string "title", null: false
  end
  create_table "checked", force: :cascade do |t|
    t.string "name", null: false
    t.integer "count", null: false
    t.integer "rank", null: false
  end
end
"##,
        )
}

pub const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

def refused(label)
  outcome = "saved"
  begin
    yield
  rescue ActiveRecord::NotNullViolation
    outcome = "refused"
  end
  check(label, outcome, "refused")
end

def full(code)
  Gadget.new(code: code, quantity: 0, ratio: 1.5, flag: false, day: Date.new(2026, 1, 2), at: Time.utc(2026, 1, 2, 3, 4, 5), status: "low")
end

g = Gadget.new(name: "x")
check("unset", g.unset, [true, true, false, true, true, true, true, true, true])
check("label", [g.label, full("").label, full("q").label], ["none", "none", "Q"])
check("defaults stay", [g.note, g.stock], ["", 3])
refused("nothing assigned") { g.save! }
refused("save") { Gadget.new(name: "x").save }

missing = full("a")
missing.code = nil
refused("no code") { missing.save! }
missing = full("a")
missing.quantity = nil
refused("no quantity") { missing.save! }
missing = full("a")
missing.ratio = nil
refused("no ratio") { missing.save! }
missing = full("a")
missing.flag = nil
refused("no flag") { missing.save! }
missing = full("a")
missing.day = nil
refused("no day") { missing.save! }
missing = full("a")
missing.at = nil
refused("no at") { missing.save! }
missing = full("a")
missing.status = nil
refused("no status") { missing.save! }
check("no row written", Gadget.count, 0)

zero = full("")
zero.save!
row = Gadget.find(zero.id)
check("an assigned zero value is kept", [row.code, row.quantity, row.flag, row.status, row.stock], ["", 0, false, "low", 3])
refused("update to nil") { row.update!(code: nil) }
check("the row is unchanged", Gadget.find(zero.id).code, "")

check("new foreign key", Book.new.shelf_id, nil)
refused("no shelf") { Book.create!(title: "loose") }
shelf = Shelf.create!(title: "s")
check("with a shelf", Book.create!(title: "b", shelf_id: shelf.id).shelf_id, shelf.id)

checked = Checked.new
check("invalid", checked.valid?, false)
check("messages", checked.errors.to_a, ["Name can't be blank", "Name is too short (minimum is 2 characters)", "Count is not a number", "Rank can't be blank"])
Checked.create!(name: "ab", count: 0, rank: 0)
puts "unassigned not null passed"
"##;
