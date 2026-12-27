//! `belongs_to …, polymorphic: true, foreign_type:`, whose class name is in the column it names. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table "notes" do |t|
    t.string "text"
    t.integer "owner_id"
    t.string "owner_kind"
  end
  create_table "people" do |t|
    t.string "name"
  end
  create_table "teams" do |t|
    t.string "name"
  end
end
"#,
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/person.rb", "class Person < ApplicationRecord\nend\n")
        .write("app/models/team.rb", "class Team < ApplicationRecord\nend\n")
        .write(
            "app/models/note.rb",
            r#"class Note < ApplicationRecord
  belongs_to :author, polymorphic: true, foreign_key: "owner_id", foreign_type: "owner_kind", optional: true
  validates :text, uniqueness: { scope: :author }

  def self.read
    person = Person.create!(name: "p")
    team = Team.create!(name: "t")
    note = create!(text: "a", author: person)
    other = new(text: "a", author: team)
    same = new(text: "a", author: person)
    lines = [find(note.id).owner_kind, find(note.id).author.name, where(author: person).count, where(author: team).count, other.valid?, same.valid?]
    note.update!(author: team)
    lines << find(note.id).owner_kind << find(note.id).author.name << where(author: team).pluck(:text)
    note.update!(author: nil)
    lines << find(note.id).owner_kind << find(note.id).owner_id
  end
end
"#,
        )
}

pub const SCRIPT: &str = r#"got = Note.read
raise got.inspect unless got == ["Person", "p", 1, 0, true, false, "Team", "t", ["a"], nil, nil]
puts "foreign type passed"
"#;
