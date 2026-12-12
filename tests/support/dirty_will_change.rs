//! `<col>_will_change!` answers ActiveModel::Dirty's, shared by the Ruby lane and the Spinel lane: the column is
//! pending with its value unchanged, so the next save writes it over what another copy of the row wrote, and the
//! mark ends with that save, with `clear_<col>_change`, or with a touch that writes `updated_at` (which ends every
//! mark and keeps real changes, as Rails' touch runs `changes_applied`). A model with no timestamp keeps its marks
//! through a touch. A plain class sends it on a record it was handed, which is demand for it as a model body's send
//! is. The expected values are ActiveRecord 8.1.4's answers.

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
        .write("app/models/launcher.rb", r##"class Launcher
  def self.restart(run)
    run.answered_at_will_change!
    run.update!(name: "restarted", answered_at: nil)
  end

  def self.mark(run)
    run.name_will_change!
  end

  def self.clear(run)
    run.clear_name_change
  end

  def self.pending(run)
    run.name_changed?
  end

  def self.mark_stamp(run)
    run.updated_at_will_change!
  end

  def self.mark_note(note)
    note.name_will_change!
  end

  def self.note_pending(note)
    note.name_changed?
  end
end
"##)
        .write("app/models/dirty_will_change_probe.rb", r##"module DirtyWillChangeProbe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    run = Run.create!(name: "first")
    Run.find(run.id).update!(answered_at: Time.now.utc)
    Launcher.restart(run)
    check("the marked column is written though it reads nil", Run.find(run.id).answered_at.nil?)
    check("and is saved as unchanged", run.saved_changes.key?("answered_at") && !run.changed?)
    Run.find(run.id).update!(answered_at: Time.now.utc)
    run.update!(name: "again", answered_at: nil)
    check("an unmarked nil over nil is not written", !Run.find(run.id).answered_at.nil?)
    Launcher.mark(run)
    check("a mark is pending", Launcher.pending(run) && run.changed?)
    check("as the unchanged pair", run.changes_to_save["name"] == ["again", "again"])
    run.save!
    check("the save ends the mark", !Launcher.pending(run) && run.saved_changes["name"] == ["again", "again"])
    Launcher.mark(run)
    Launcher.clear(run)
    check("clear forgets the mark", !run.changed?)
    Launcher.mark(run)
    run.name = "second"
    check("an assignment after the mark", run.changes_to_save["name"] == ["again", "second"])
    stamped = Run.create!(name: "stamped")
    Launcher.mark_stamp(stamped)
    stamped.touch
    check("a touch ends the timestamp's mark", !stamped.changed?)
    Run.where(id: stamped.id).update_all(updated_at: Time.utc(2000, 1, 1))
    stamped.save!
    check("and the next save does not write the timestamp again", Run.find(stamped.id).updated_at.year == 2000)
    Launcher.mark(stamped)
    stamped.touch
    check("a touch ends every mark", !Launcher.pending(stamped))
    stamped.name = "moved"
    stamped.touch
    check("and keeps a real change", stamped.changes_to_save["name"] == ["stamped", "moved"])
    note = Note.create!(name: "bare")
    Launcher.mark_note(note)
    note.touch
    check("a touch with no timestamp to write keeps the mark", Launcher.note_pending(note))
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "runs", force: :cascade do |t|
    t.string "name"
    t.datetime "answered_at"
    t.timestamps
  end
  create_table "notes", force: :cascade do |t|
    t.string "name"
  end
end
"##)
}

pub const SCRIPT: &str = "DirtyWillChangeProbe.run\nputs \"probe passed\"\n";
