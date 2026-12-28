//! What `record[:born_at]`, `born_at_was`, `changes` and `saved_changes` answer for a time and a date column: the values
//! their readers do, not the stored text. `EXPECTED` is what ActiveRecord 8.1.4 prints.

use super::emit_and_run;

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

pub const EXPECTED: &str = r##"2020-01-02 03:04:05
2020-01-02 03:04:05
2020-01-02 03:04:05
2020-01-02 03:04:05
2020-01-02 03:04:05
2020-01-02 03:05:05
nil
2021-02-03 04:05:06
born_at=2020-01-02 03:04:05 name="ann"
2022-01-01 00:00:00
["born_at"]
["born_at"]
true
2022-01-01 00:00:00
false
["admin"]
2023-01-01 00:00:00
2023-01-01 00:00:00
2023-01-01 00:00:00
false
2023-01-01 00:00:00
true
true
1
["2023-01-01 00:00:00"]
["2023-01-01 00:00:00"]
true
2.5
Date
was 2020-01-01 00:00:00 2020-01-01 00:00:00 2020-01-01 00:00:00
pending 2020-01-01 00:00:00 {"born_at" => ["2020-01-01 00:00:00", "2021-01-01 00:00:00"]} ["2020-01-01 00:00:00", "2021-01-01 00:00:00"] 2020-01-01 00:00:00
saved 2020-01-01 00:00:00 2020-01-01 00:00:00 ["2020-01-01 00:00:00", "2021-01-01 00:00:00"] {"born_at" => ["2020-01-01 00:00:00", "2021-01-01 00:00:00"]} ["2020-01-01 00:00:00", "2021-01-01 00:00:00"]
date Date
date Date [Date, Date] [Date, Date]
date [Date, Date] Date
restored 2021-01-01 00:00:00 false
true
false
["born_at"]
true
true
{"name" => ["c", "zz"]}
{"name" => "c"}
"##;

pub const ZONE_SCRIPT: &str = "ZoneProbe.run\nputs \"probe passed\"\n";

/// The same in a zone of the app's own, and once the record is frozen.
pub const ZONE_EXPECTED: &str = r##"2020-01-03 05:04:05 +0900
2020-01-03 05:04:05 +0900
2020-01-03 05:04:05 +0900
2020-01-03 05:04:05 +0900
2020-01-03 05:04:05 +0900
2020-01-03 05:04:05 +0900
2021-01-02 05:00:00 +0900
2020-01-03 05:04:05 +0900
2021-01-02 05:00:00 +0900
2021-01-02 05:00:00 +0900
2021-01-02 05:00:00 +0900
2021-01-02 05:00:00 +0900
2020-01-03 05:04:05 +0900
["born_at"]
true
["born_at"]
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##,
        )
        .write(
            "app/models/author.rb",
            r##"class Author < ApplicationRecord
  has_many :books

  def shout
    name.upcase
  end
end
"##,
        )
        .write(
            "app/models/book.rb",
            r##"class Book < ApplicationRecord
  belongs_to :author

  def label
    "#{title}!"
  end
end
"##,
        )
        .write(
            "app/models/zone_probe.rb",
            r##"class ZoneProbe
  def self.kind(value)
    value.is_a?(String) || value.nil? ? value.inspect : value.strftime("%F %T %z")
  end

  def self.run
    Time.use_zone("Asia/Tokyo") { zoned }
  end

  def self.zoned
    a = Author.create!(name: "ann", born_at: Time.utc(2020, 1, 2, 20, 4, 5))
    a = Author.find(a.id)
    key = "born_at"
    puts kind(a.born_at), kind(a[:born_at]), kind(a[key]), kind(a.read_attribute(:born_at)), kind(a.slice(:born_at)["born_at"]), kind(a.born_at_was)
    a.born_at = Time.utc(2021, 1, 1, 20)
    puts kind(a[:born_at]), kind(a.changes["born_at"][0]), kind(a.born_at_change[1])
    a.save!
    puts kind(a.saved_changes["born_at"][1])
    puts Time.use_zone("UTC") { kind(a.saved_changes["born_at"][1]) }
    puts kind(a.saved_changes["born_at"][1]), kind(a.born_at_previously_was)
    a.freeze
    puts a.saved_changes.keys.inspect
    b = Author.find(a.id)
    b.update!(born_at: Time.utc(2022, 1, 1))
    b.freeze
    puts b.saved_changes?, b.saved_changes.keys.inspect
  end
end
"##,
        )
        .write(
            "app/models/probe.rb",
            r##"class Probe
  def self.kind(value)
    value.is_a?(String) || value.nil? ? value.inspect : value.respond_to?(:strftime) ? value.strftime("%F %T") : value.to_s
  end

  def self.run
    Author.create!(name: "ann", admin: true, born_at: Time.utc(2020, 1, 2, 3, 4, 5), score: 1.5)
    Book.create!(title: "T", author: Author.first, out_on: Date.new(2024, 5, 6))
    a = Author.first
    puts kind(a[:born_at]), kind(a["born_at"]), kind(a.read_attribute(:born_at))
    column = "born_at"
    puts kind(a[column]), kind(a[column.to_sym])
    puts kind(a[:born_at] + 60)
    puts kind(Author.new(name: "b")[:born_at])
    puts kind(Author.new(born_at: "2021-02-03 04:05:06")[:born_at])
    puts a.slice(:born_at, :name).map { |k, v| "#{k}=#{kind(v)}" }.join(" ")
    a[:born_at] = Time.utc(2022, 1, 1)
    puts kind(a[:born_at]), a.changed.inspect, a.changes.keys.inspect, a.born_at_changed?
    a.save!
    puts kind(Author.find(a.id)[:born_at]), a.changed?
    a.toggle(:admin)
    a[:born_at] = a[:born_at]
    puts a.changed.inspect
    a.reload
    a.update_columns(born_at: Time.utc(2023, 1, 1))
    puts kind(a[:born_at]), kind(a.born_at_was), kind(a.attribute_was(:born_at)), a.changed?
    b = a.dup
    puts kind(b[:born_at])
    puts a.has_attribute?(:born_at), a.attribute_present?(:born_at)
    puts Author.where(born_at: a[:born_at]).count
    puts Author.order(:born_at).pluck(:born_at).map { |t| kind(t) }.inspect
    puts Author.all.group_by { |x| x[:born_at] }.keys.map { |t| kind(t) }.inspect
    puts Author.select(:id, :born_at).first[:born_at] == a[:born_at]
    puts a.increment(:score).score.to_s
    puts Book.first[:out_on].class
    c = Author.create!(name: "c", born_at: Time.utc(2020, 1, 1))
    c = Author.find(c.id)
    puts "was #{kind(c.born_at_was)} #{kind(c.born_at_in_database)} #{kind(c.attribute_in_database(:born_at))}"
    c.born_at = Time.utc(2021, 1, 1)
    puts "pending #{kind(c.born_at_was)} #{c.changes.transform_values { |v| v.map { |x| kind(x) } }} #{c.born_at_change.map { |x| kind(x) }} #{kind(c.changed_attributes["born_at"])}"
    c.save!
    puts "saved #{kind(c.born_at_before_last_save)} #{kind(c.born_at_previously_was)} #{c.saved_change_to_born_at.map { |x| kind(x) }} #{c.saved_changes.transform_values { |v| v.map { |x| kind(x) } }} #{c.previous_changes["born_at"].map { |x| kind(x) }}"
    e = Book.find(Book.first.id)
    puts "date #{e.out_on_was.class}"
    e.out_on = Date.new(2025, 1, 1)
    puts "date #{e.out_on_was.class} #{e.changes["out_on"].map(&:class)} #{e.out_on_change.map(&:class)}"
    e.save!
    puts "date #{e.saved_changes["out_on"].map(&:class)} #{e.out_on_before_last_save.class}"
    f = Author.find(c.id)
    f.born_at = Time.utc(2022, 2, 2)
    f.restore_attributes
    puts "restored #{kind(f.born_at)} #{f.changed?}"
    f.born_at = Time.utc(2022, 2, 2, 1, 2, 3)
    f.save!
    puts f.saved_change_to_born_at?, f.saved_change_to_name?, f.saved_changes.keys.inspect, f.saved_changes?
    puts f.born_at_was > Time.utc(2000, 1, 1)
    f.name = "zz"
    puts f.changes.inspect, f.changed_attributes.inspect
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "authors", force: :cascade do |t|
    t.string "name"
    t.boolean "admin"
    t.datetime "born_at"
    t.decimal "score", precision: 8, scale: 2
  end
  create_table "books", force: :cascade do |t|
    t.string "title"
    t.integer "author_id"
    t.date "out_on"
  end
  create_table "tags", force: :cascade do |t|
    t.string "name"
    t.string "color"
  end
end
"##,
        )
}
