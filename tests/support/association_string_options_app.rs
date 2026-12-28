//! `through:`, `source:` and `as:` given as Strings, which Rails reads as it does Symbols. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/library.rb", "class Library < ApplicationRecord\n  has_many :readers\n  has_many :reader_goals, through: \"readers\", source: \"goals\"\nend\n")
        .write("app/models/reader.rb", "class Reader < ApplicationRecord\n  belongs_to :library\n  has_many :goals, as: \"owner\"\nend\n")
        .write("app/models/goal.rb", "class Goal < ApplicationRecord\n  belongs_to :owner, polymorphic: true\n  scope :by_year, ->(year) { where(year: year) }\nend\n")
        .write("app/models/report.rb", REPORT)
}

const SCHEMA: &str = r##"ActiveRecord::Schema.define(version: 1) do
  create_table "libraries" do |t|
    t.string "name"
  end
  create_table "readers" do |t|
    t.integer "library_id"
  end
  create_table "goals" do |t|
    t.string "owner_type"
    t.integer "owner_id"
    t.integer "year"
  end
end
"##;

const REPORT: &str = r##"class Report
  def self.years
    library = Library.create!(name: "main")
    reader = Reader.create!(library_id: library.id)
    [2020, 2021].each { |year| Goal.create!(owner: reader, year: year) }
    Goal.create!(owner_type: "Library", owner_id: reader.id, year: 1999)
    [
      library.reader_goals.by_year(2021).count,
      library.reader_goals.by_year(2020..2021).order(:year).map(&:year),
      library.reader_goals.order(:year).map(&:year),
      reader.goals.order(:year).map(&:year)
    ]
  end
end
"##;

pub const SCRIPT: &str = r##"got = Report.years
want = [1, [2020, 2021], [2020, 2021], [2020, 2021]]
raise got.inspect unless got == want
puts "association string options passed"
"##;
