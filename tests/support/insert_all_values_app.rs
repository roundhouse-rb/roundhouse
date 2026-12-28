//! What a bulk insert writes and answers. `EXPECTED` is Active Record 8.1.4's on the same source, over SQLite
//! (`emit_and_run::insert_all_values` runs it there too).

use super::emit_and_run;

pub const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define do
  create_table "entries", force: :cascade do |t|
    t.string "label"
    t.string "order"
    t.integer "qty"
    t.boolean "enabled"
    t.float "ratio"
    t.date "day"
    t.datetime "at"
    t.integer "status"
    t.check_constraint "qty >= 0", name: "entries_qty"
    t.check_constraint "enabled >= 0 AND enabled <= 1", name: "entries_enabled"
  end
  create_table "parcels", force: :cascade do |t|
    t.string "type"
    t.string "label"
    t.integer "tenant_id"
    t.integer "qty"
    t.check_constraint "qty >= 0", name: "parcels_qty"
  end
end
"##;

pub const ENTRY: &str = "class Entry < ActiveRecord::Base\n  enum :status, { draft: 0, live: 1 }\nend\n";
pub const PARCEL: &str = "class Parcel < ActiveRecord::Base\n  default_scope { where(tenant_id: 7) }\nend\n";
pub const CRATE: &str = "class Crate < ActiveRecord::Base\n  self.table_name = \"parcels\"\n  self.inheritance_column = nil\nend\n";
pub const SPECIAL: &str = "class SpecialParcel < Parcel\nend\n";

pub const SERVICE: &str = r##"class BulkValues
  def self.line(name, result) = "#{name}: #{result.columns.inspect} #{result.rows.inspect}"

  def self.given(value) = value

  def self.casts
    lines = []
    begin
      Entry.insert_all!([{ label: "valid", qty: 2 }, { label: "negative", qty: "-1 unit" }], returning: [:label, :qty])
    rescue ActiveRecord::CheckViolation
      lines << "text: CheckViolation #{Entry.count}"
    end
    lines << line("flag text", Entry.insert_all!([{ enabled: "false" }, { enabled: "" }], returning: [:enabled]))
    lines << line("flag number", Entry.insert_all!([{ enabled: 5 }, { enabled: 0 }, { enabled: 0.0 }], returning: [:enabled]))
    lines << line("integer", Entry.insert_all!([{ qty: 3.9 }, { qty: true }, { qty: "4 units" }, { qty: given(:word) }], returning: [:qty]))
    lines << line("float", Entry.insert_all!([{ ratio: "1.5x" }, { ratio: "" }, { ratio: true }], returning: [:ratio]))
    lines << line("string", Entry.insert_all!([{ label: true }, { label: false }, { label: given(:word) }], returning: [:label]))
    lines << line("day", Entry.insert_all!([{ day: Time.utc(2026, 1, 2, 3) }, { day: "" }], returning: [:day]))
    lines << line("enum", Entry.insert_all!([{ status: given(:live) }, { status: given("draft") }], returning: [:status]))
    lines
  end

  def self.texts
    lines = []
    days = ["2026-1-2", "2026-01-02T23:00:00-09:00", "2026-02-30", "junk", "Feb 30 2026", "2026/02/30", "Jan 2026", "January 5, 2026", "20260230", "20260228", "2026/1/5", "Mon, 05 Jan 2026 23:30:00 -0900", "2026", "Jan 5"]
    lines << line("day text", Entry.insert_all!(days.map { |day| { day: day } }, returning: [:day]))
    times = ["2026-1-2 3:04", "2026-01-02T10:00:00+09:00", "2026-01-02", ""]
    stored = Entry.insert_all!(times.map { |at| { at: at } }, returning: [:at]).rows
    lines << "time text: #{stored.map { |row| row[0].nil? ? nil : row[0].to_s[0, 19] }.inspect}"
    entry = Entry.create!(label: "bulk")
    Entry.where(id: entry.id).update_all(day: "2026-3-4", at: "2026-3-4 5:06")
    lines << "update_all: #{Entry.find(entry.id).day} #{Entry.find(entry.id).at.strftime("%Y-%m-%d %H:%M")}"
    lines
  end

  def self.scopes
    lines = []
    lines << line("default scope", Parcel.insert_all!([{ label: "a" }], returning: [:tenant_id]))
    lines << line("over the row", Parcel.insert_all!([{ label: "a", tenant_id: 9 }], returning: [:tenant_id]))
    lines << line("sti", SpecialParcel.insert_all!([{ label: "a" }], returning: [:type, :tenant_id]))
    lines << line("base", Parcel.insert_all!([{ label: "a" }], returning: [:type]))
    lines << line("plain type", Crate.where(type: "box").insert_all!([{ label: "a" }], returning: [:type]))
    lines << line("relation", Parcel.where(tenant_id: 8).insert_all!([{ label: "x" }], returning: [:tenant_id]))
    lines << line("over label", Parcel.where(label: "q").insert_all!([{ label: "x" }], returning: [:label]))
    lines << line("one", Entry.where(qty: 8).insert!({ label: "x" }, returning: [:qty, :label]))
    lines << line("no value", Entry.where("qty > 1").insert_all([{ label: "x" }], returning: [:qty, :label]))
    lines
  end

  def self.columns
    lines = []
    lines << line("repeated", Entry.insert_all!([{ label: "x", qty: 3 }], returning: [:qty, :label, :qty]))
    lines << line("reserved", Entry.insert_all!([{ label: "item", order: "first" }], returning: [:order]))
    Entry.upsert_all([{ id: 900, order: "first" }])
    Entry.upsert_all([{ id: 900, order: "second" }])
    lines << "upsert: #{Entry.find(900).order}"
    lines
  end

  def self.all = casts + texts + scopes + columns
end
"##;

pub const EXPECTED: &str = r##"text: CheckViolation 0
flag text: ["enabled"] [[0], [nil]]
flag number: ["enabled"] [[1], [0], [1]]
integer: ["qty"] [[3], [1], [4], [nil]]
float: ["ratio"] [[1.5], [nil], [1.0]]
string: ["label"] [["t"], ["f"], ["word"]]
day: ["day"] [["2026-01-02"], [nil]]
enum: ["status"] [[1], [0]]
day text: ["day"] [["2026-01-02"], ["2026-01-02"], [nil], [nil], [nil], [nil], [nil], ["2026-01-05"], [nil], ["2026-02-28"], ["2026-01-05"], ["2026-01-05"], [nil], [nil]]
time text: ["2026-01-02 03:04:00", "2026-01-02 01:00:00", "2026-01-02 00:00:00", nil]
update_all: 2026-03-04 2026-03-04 05:06
default scope: ["tenant_id"] [[7]]
over the row: ["tenant_id"] [[7]]
sti: ["type", "tenant_id"] [["SpecialParcel", 7]]
base: ["type"] [[nil]]
plain type: ["type"] [["box"]]
relation: ["tenant_id"] [[8]]
over label: ["label"] [["q"]]
one: ["qty", "label"] [[8, "x"]]
no value: ["qty", "label"] [[nil, "x"]]
repeated: ["qty", "label", "qty"] [[3, "x", 3]]
reserved: ["order"] [["first"]]
upsert: second
"##;

pub const DRIVER: &str = "BulkValues.all.each { |line| puts line }\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/entry.rb", ENTRY)
        .write("app/models/parcel.rb", PARCEL)
        .write("app/models/special_parcel.rb", SPECIAL)
        .write("app/models/crate.rb", CRATE)
        .write("app/services/bulk_values.rb", SERVICE)
}
