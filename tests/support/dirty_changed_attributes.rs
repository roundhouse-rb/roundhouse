//! `changed_attributes` answers ActiveModel::Dirty's, shared by the Ruby lane and the Spinel lane: each pending
//! column with its value before the change, read with a String or a Symbol key. A column set back to its value is not
//! pending, a save clears it, and a forced change keeps the value. A plain class reads the column names from a record
//! it was handed. An array column's value before the change is a copy, so appending to it leaves the record's pending
//! append to be saved. The expected values are ActiveRecord 8.1.4's answers.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/run.rb", r##"class Run < ApplicationRecord
end
"##)
        .write("app/models/board.rb", r##"class Board < ApplicationRecord
end
"##)
        .write("app/models/writer.rb", r##"class Writer
  def self.pending(run)
    run.changed_attributes.keys
  end
end
"##)
        .write("app/models/dirty_changed_attributes_probe.rb", r##"module DirtyChangedAttributesProbe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    run = Run.find(Run.create!(name: "first", count: 1).id)
    check("nothing is pending after a load", run.changed_attributes.empty?)
    run.name = "second"
    run.count = 2
    check("each pending column with its value before the change", run.changed_attributes == { "name" => "first", "count" => 1 })
    check("read with a Symbol key", run.changed_attributes[:name] == "first" && run.changed_attributes[:count] == 1)
    check("the column names, read by a plain class", Writer.pending(run) == ["name", "count"])
    run.name = "first"
    check("a column set back to its value is not pending", Writer.pending(run) == ["count"])
    run.save!
    check("a save clears it", run.changed_attributes.empty?)
    run.name_will_change!
    check("a forced change keeps the value", run.changed_attributes[:name] == "first" && Writer.pending(run) == ["name"])
    fresh = Run.new(name: "new")
    check("a new record's assigned column was nil", Writer.pending(fresh) == ["name"] && fresh.changed_attributes[:name].nil?)
    board = Board.find(Board.create!(labels: ["a"]).id)
    board.labels << "z"
    board.changed_attributes["labels"] << "z"
    check("an Array's value before the change is a copy", board.changed_attributes["labels"] == ["a"])
    board.save!
    check("the append is saved after the copy was changed", Board.find(board.id).labels == ["a", "z"])
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "runs", force: :cascade do |t|
    t.string "name"
    t.integer "count"
  end
  create_table "boards", force: :cascade do |t|
    t.string "labels", array: true, default: [], null: false
  end
end
"##)
}

pub const SCRIPT: &str = "DirtyChangedAttributesProbe.run\nputs \"probe passed\"\n";
