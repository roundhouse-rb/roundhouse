//! Aliases a `select` names in a list, and in a chain that starts at an association. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/library.rb", "class Library < ApplicationRecord\n  has_many :loans\n  has_many :notes\n\n  def busiest = loans.group(:reader_id).select(\"COUNT(*) AS loans_each\").order(loans_each: :desc).map(&:loans_each)\nend\n")
        .write("app/models/reader.rb", "class Reader < ApplicationRecord\n  has_many :notes, class_name: \"Loan\"\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\nend\n")
        .write("app/models/loan.rb", LOAN)
        .write("app/models/tally.rb", DESK)
}

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table "libraries" do |t|
    t.string "name"
  end
  create_table "readers" do |t|
    t.string "name"
  end
  create_table "notes" do |t|
    t.integer "library_id"
  end
  create_table "loans" do |t|
    t.integer "library_id"
    t.integer "reader_id"
    t.integer "book_id"
  end
end
"#;

const LOAN: &str = r#"class Loan < ApplicationRecord
  scope :since, ->(id) { where("loans.id >= ?", id) }
  scope :counted, -> { select(["COUNT(loans.id) as loan_count", "COUNT(DISTINCT(reader_id)) as reader_count"]).since(0) }
  scope :per_library, -> { select([:library_id, "COUNT(*) as loans_made"]).group(:library_id).order(:library_id) }
end
"#;

const DESK: &str = r#"class Desk
  def self.seed
    one = Library.create!(name: "one")
    two = Library.create!(name: "two")
    [[one, 1, 5], [one, 1, 6], [one, 2, 5], [two, 3, 9]].each { |library, reader, book| Loan.create!(library_id: library.id, reader_id: reader, book_id: book) }
    one
  end

  def self.totals = Loan.counted.map { |row| [row.loan_count, row.reader_count] }

  def self.libraries = Loan.per_library.map { |row| [row.library_id, row.loans_made] }

  def self.titles(library)
    library.loans.since(0).where(reader_id: [1, 2]).group(:reader_id).select("reader_id, COUNT(DISTINCT book_id) AS title_count").order(:reader_id).map { |row| [row.reader_id, row.title_count] }
  end

  def self.plain(library)
    library.loans.first.title_count
  rescue NoMethodError
    "no such method"
  end
end
"#;

pub const SCRIPT: &str = r#"one = Desk.seed
got = [Desk.totals, Desk.libraries.map(&:last), Desk.titles(one), one.busiest, Desk.plain(one)]
want = [[[4, 3]], [3, 1], [[1, 2], [2, 1]], [2, 1], "no such method"]
raise got.inspect unless got == want
puts "select alias forms passed"
"#;
