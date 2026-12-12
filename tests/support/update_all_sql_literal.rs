//! `update_all` with an Arel node in its Hash answers as Active Record's does, shared by the Ruby lane and the Spinel
//! lane: an `Arel.sql` fragment is written as SQL (in parentheses, as Rails' Grouping writes it), also with a bind and
//! beside a plain value, and a String that reads like SQL is still a value. An `Arel::Attribute` copies a column, its
//! table and name quoted, also for a table named by an SQL keyword (`values`). The expected values are ActiveRecord
//! 8.1.4's answers.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/counter.rb", r##"class Counter < ApplicationRecord
end
"##)
        .write("app/models/value.rb", r##"class Value < ApplicationRecord
end
"##)
        .write("app/models/bumper.rb", r##"class Bumper
  def self.bump(counter, by)
    Counter.where(id: counter.id).update_all(n: Arel.sql("n + ?", by))
  end
end
"##)
        .write("app/models/update_all_sql_literal_probe.rb", r##"module UpdateAllSqlLiteralProbe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    counter = Counter.create!(n: 0, name: "a")
    Counter.create!(n: 0, name: "other")
    2.times { Counter.where(id: counter.id).update_all(n: Arel.sql("n + 1")) }
    check("an Arel.sql fragment is SQL", Counter.find(counter.id).n == 2)
    check("with a bind", Bumper.bump(counter, 3) == 1 && Counter.find(counter.id).n == 5)
    Counter.where(id: counter.id).update_all(n: Arel.sql("n * 2"), name: "b")
    check("beside a plain value", Counter.find(counter.id).n == 10 && Counter.find(counter.id).name == "b")
    Counter.where(id: counter.id).update_all(name: "n + 1")
    check("a String is a value", Counter.find(counter.id).name == "n + 1")
    check("the other row is untouched", Counter.find_by(name: "other").n == 0)
    value = Value.create!(n: 1, m: 5)
    Value.where(id: value.id).update_all(n: Value.arel_table[:m])
    check("a column of a table named by a keyword is copied", Value.find(value.id).n == 5)
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "counters", force: :cascade do |t|
    t.integer "n"
    t.string "name"
  end
  create_table "values", force: :cascade do |t|
    t.integer "n"
    t.integer "m"
  end
end
"##)
}

pub const SCRIPT: &str = "UpdateAllSqlLiteralProbe.run\nputs \"probe passed\"\n";
