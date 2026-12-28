//! A `scope` whose body maps its rows answers what the block does, not records. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/reader.rb", "class Reader < ApplicationRecord\n  has_many :goals\n\n  def shout = \"#{name}!\"\nend\n")
        .write("app/models/goal.rb", GOAL)
        .write("app/models/report.rb", REPORT)
}

const SCHEMA: &str = r##"ActiveRecord::Schema.define(version: 1) do
  create_table "readers" do |t|
    t.string "name"
  end
  create_table "goals" do |t|
    t.integer "reader_id"
    t.integer "year"
  end
end
"##;

const GOAL: &str = r##"class Goal < ApplicationRecord
  belongs_to :reader
  scope :readers_in, ->(year) { where(year: year).map(&:reader) }
  scope :year_list, -> { order(:year).map { |goal| goal.year } }
  scope :late_list, -> { where("year > 2020").year_list }
end
"##;

const REPORT: &str = r##"class Report
  def self.run
    ann = Reader.create!(name: "ann")
    bob = Reader.create!(name: "bob")
    [[ann, 2020], [ann, 2020], [bob, 2021]].each { |reader, year| Goal.create!(reader_id: reader.id, year: year) }
    [
      Goal.order(:id).readers_in(2020).uniq.map { |reader| reader.shout },
      ann.goals.readers_in(2020).map { |reader| reader.goals.count },
      Goal.year_list,
      Goal.late_list,
      Goal.readers_in(1999)
    ]
  end
end
"##;

pub const SCRIPT: &str = r##"got = Report.run
want = [["ann!"], [2, 2], [2020, 2020, 2021], [2021], []]
raise got.inspect unless got == want
puts "array answering scope passed"
"##;
