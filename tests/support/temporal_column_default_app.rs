//! A date or time column's `default:` in the schema is what a new record starts with. The answers are Rails 8.1.4's.

use super::emit_and_run;

const COLUMNS: &str = "create_table \"spans\", force: :cascade do |t|\n    t.string \"name\"\n    t.date \"due\", default: \"2026-01-02\"\n    t.date \"kept\", default: \"2026-01-02\", null: false\n    t.datetime \"starts_at\", default: \"2026-01-02 03:04:05\"\n    t.datetime \"ends_at\", default: \"2026-01-02 03:04:05.123456\"\n    t.time \"opens\", default: \"2000-01-01 09:30:00\"\n    t.date \"plain\"\n  end\n\n  create_table \"articles\", force: :cascade do |t|";

pub const SCRIPT: &str = r##"def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end
span = Span.new(name: "a")
check("new", [span.due.to_s, span.kept.to_s, span.plain.nil?], ["2026-01-02", "2026-01-02", true])
check("times", [span.starts_at.strftime("%F %T"), span.ends_at.usec, span.opens.strftime("%T")], ["2026-01-02 03:04:05", 123456, "09:30:00"])
given = Span.new(due: Date.new(2025, 5, 6), starts_at: nil)
check("given", [given.due.to_s, given.starts_at.nil?, given.kept.to_s], ["2025-05-06", true, "2026-01-02"])
check("nil", Span.new(due: nil).due.nil?, true)
span.save!
found = Span.find(span.id)
check("saved", [found.due.to_s, found.starts_at.strftime("%F %T"), found.opens.strftime("%T")], ["2026-01-02", "2026-01-02 03:04:05", "09:30:00"])
check("found by it", Span.where(starts_at: Time.utc(2026, 1, 2, 3, 4, 5)).count, 1)
Span.insert_all([{ name: "b" }])
raw = Span.find_by(name: "b")
check("insert_all", [raw.due.to_s, raw.kept.to_s, raw.starts_at.strftime("%F %T")], ["2026-01-02", "2026-01-02", "2026-01-02 03:04:05"])
puts "temporal defaults passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|", COLUMNS)
        .write("app/models/span.rb", "class Span < ApplicationRecord\nend\n")
}
