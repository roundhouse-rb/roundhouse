//! `changes_applied` answers ActiveModel::Dirty's, shared by the Ruby lane and the Spinel lane: a plain class writes
//! the row with `update_all` and applies the record's changes, so nothing is pending, the applied change is the last
//! save's, the applied value is the new baseline and the next save writes only what changed after it. A forced change
//! is applied too, and after a touch only what is pending is applied. The expected values are ActiveRecord 8.1.4's
//! answers.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/run.rb", r##"class Run < ApplicationRecord
end
"##)
        .write("app/models/note.rb", r##"class Note < ApplicationRecord
end
"##)
        .write("app/models/writer.rb", r##"class Writer
  def self.write(run)
    applied = Run.where(id: run.id).update_all(name: run.name) == 1
    run.changes_applied if applied
    applied
  end
end
"##)
        .write("app/models/dirty_changes_applied_probe.rb", r##"module DirtyChangesAppliedProbe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    run = Run.find(Run.create!(name: "first", count: 1).id)
    run.name = "second"
    check("the row is written by update_all", Writer.write(run) && Run.find(run.id).name == "second")
    check("nothing is pending after changes_applied", !run.changed? && run.changes_to_save.empty?)
    check("the applied change is the last save's", run.saved_changes == { "name" => ["first", "second"] })
    check("the applied value is the new baseline", run.attribute_was("name") == "second")
    Run.where(id: run.id).update_all(name: "other")
    run.count = 2
    run.save!
    check("the next save writes only what changed after it", Run.find(run.id).name == "other" && Run.find(run.id).count == 2)
    run.name_will_change!
    run.changes_applied
    check("a forced change is applied too", !run.changed? && run.saved_changes["name"] == ["second", "second"])
    note = Note.find(Note.create!(name: "a").id)
    note.touch
    note.changes_applied
    check("a touched timestamp is not applied again", note.saved_changes.empty?)
    note.name = "b"
    note.touch
    note.changes_applied
    check("after a touch only the pending column is applied", note.saved_changes.keys == ["name"])
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "runs", force: :cascade do |t|
    t.string "name"
    t.integer "count"
  end
  create_table "notes", force: :cascade do |t|
    t.string "name"
    t.timestamps
  end
end
"##)
}

pub const SCRIPT: &str = "DirtyChangesAppliedProbe.run\nputs \"probe passed\"\n";
