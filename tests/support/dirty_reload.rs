//! `reload` drops the record's ActiveModel::Dirty state as Rails' does, shared by the Ruby lane and the Spinel lane:
//! a column another copy wrote is not pending after the reload, so the next save does not write it back; the last
//! save's changes, a create's `previously_new_record?` and a `<col>_will_change!` mark are gone; and a row read with a
//! partial `select` has every column after the reload. The expected values are ActiveRecord 8.1.4's answers.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/run.rb", r##"class Run < ApplicationRecord
end
"##)
        .write("app/models/dirty_reload_probe.rb", r##"module DirtyReloadProbe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    created = Run.create!(name: "created")
    created.reload
    check("a created record is not new after a reload", !created.previously_new_record? && created.saved_changes.empty?)
    run = Run.find(Run.create!(name: "first", count: 1).id)
    Run.find(run.id).update!(name: "other")
    run.reload
    check("another copy's write is not pending after a reload", run.name == "other" && !run.changed? && run.changes.empty?)
    Run.find(run.id).update!(name: "third")
    run.count = 2
    run.save!
    check("the next save writes only what changed after the reload", Run.find(run.id).name == "third" && Run.find(run.id).count == 2)
    run.update!(name: "mine")
    run.reload
    check("the last save's changes are gone", run.saved_changes.empty? && !run.saved_change_to_attribute?(:name))
    run.name_will_change!
    run.reload
    check("a will_change! mark is gone", !run.changed?)
    partial = Run.select(:id, :name).find(run.id)
    partial.reload
    check("a partial row has every column", partial.has_attribute?(:count) && partial.count == 2)
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "runs", force: :cascade do |t|
    t.string "name"
    t.integer "count"
  end
end
"##)
}

pub const SCRIPT: &str = "DirtyReloadProbe.run\nputs \"probe passed\"\n";
