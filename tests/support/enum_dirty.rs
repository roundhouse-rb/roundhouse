//! An enum column's `<col>_changed?` compares labels with labels, on a created, a found and a new record and on a
//! subclass's. The expected lines are ActiveRecord 8.1.4's answers to the same model.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/urgent.rb", "class Urgent < Ticket\nend\n")
        .write("app/models/ticket.rb", r##"class Ticket < ApplicationRecord
  enum :state, { open: 0, shut: 1 }
  enum :level, [:low, :high], prefix: true
  def rank = super || 7

  def self.asked
    a = create!(name: "s", state: :open, level: :high)
    lines = [[a.state_changed?, a.level_changed?, a.rank_changed?, a.changed?, a.has_changes_to_save?, a.will_save_change_to_state?, a.attribute_changed?(:state)]]
    a.state = :shut
    lines << [a.state_changed?, a.state_was, a.changes]
    a.state = :open
    lines << [a.state_changed?, a.changed]
    a.state = :shut
    a.save!
    lines << [a.state_changed?, a.changed, a.saved_change_to_state]
    f = find(a.id)
    lines << [f.state_changed?, f.level_changed?, f.rank_changed?]
    f.name = "z"
    lines << [f.state_changed?, f.level_changed?, f.rank_changed?, f.changed]
    f.state = 0
    lines << [f.state_changed?, f.state_was]
    f.state = nil
    lines << [f.state_changed?, f.changes["state"]]
    f.reload
    lines << [f.state_changed?, f.rank_changed?]
    n = new
    lines << [n.state_changed?, n.level_changed?, n.rank_changed?]
    n.state = :open
    lines << [n.state_changed?, n.state_was]
    child = Urgent.create!(name: "u", state: :shut)
    lines << [child.state_changed?, child.class.find(child.id).state_changed?]
    lines.map(&:inspect)
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "tickets", force: :cascade do |t|
    t.string "type"
    t.string "name"
    t.integer "state"
    t.integer "level", default: 0, null: false
    t.integer "rank"
  end
end
"##)
}

pub const SCRIPT: &str = "puts Ticket.asked\n";

pub const RAILS: &str = r##"[false, false, false, false, false, false, false]
[true, "open", {"state" => ["open", "shut"]}]
[false, []]
[false, [], ["open", "shut"]]
[false, false, false]
[false, false, false, ["name"]]
[true, "shut"]
[true, ["shut", nil]]
[false, false]
[false, false, false]
[true, nil]
[false, false]
"##;
