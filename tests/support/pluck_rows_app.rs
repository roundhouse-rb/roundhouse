//! ActiveSupport's `pluck` over rows held in memory: a tuple by its position, a list that `map` or a block made, a `pluck` of a
//! `pluck`. An element that is nil raises, as `nil[key]` does. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/reader.rb", "class Reader < ApplicationRecord\nend\n")
        .write("app/models/loan.rb", "class Loan < ApplicationRecord\n  belongs_to :reader, optional: true\nend\n")
        .write("app/models/rows.rb", ROWS)
}

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table "readers" do |t|
    t.string "email"
    t.boolean "active"
  end
  create_table "loans" do |t|
    t.integer "reader_id"
    t.integer "book_id"
    t.string "note"
  end
end
"#;

const ROWS: &str = r#"class Rows
  def self.seed
    ann = Reader.create!(email: "ann", active: true)
    bob = Reader.create!(email: "bob", active: false)
    Loan.create!(reader_id: ann.id, book_id: 7, note: "a")
    Loan.create!(reader_id: bob.id, note: "b")
  end

  def self.columns
    pairs = Loan.order(:id).pluck(:book_id, :note)
    [pairs.pluck(0), pairs.pluck(1), pairs.pluck(-1), pairs.pluck(5), Loan.where(book_id: pairs.pluck(0)).count]
  end

  def self.emails = Loan.order(:id).map(&:reader).filter { |reader| reader.active }.pluck(:email)

  def self.all_emails = Loan.order(:id).map(&:reader).compact.pluck(:email, :active)

  def self.found = Loan.order(:id).map { |loan| Reader.find_by(id: loan.reader_id) }.pluck(:email)

  def self.nested(key)
    [{ row: { "a" => 1 } }, { row: { "a" => 2 } }].pluck(:row).pluck(key)
  end

  def self.with_nil
    Loan.create!(note: "none")
    Loan.order(:id).map(&:reader).select { |reader| reader.nil? || reader.active }.pluck(:email)
  rescue NoMethodError => e
    e.message.end_with?("for nil") ? "raised" : e.message
  end
end
"#;

pub const SCRIPT: &str = r#"Rows.seed
got = [Rows.columns, Rows.found, Rows.emails, Rows.all_emails, Rows.nested("a"), Rows.with_nil]
want = [[[7, nil], ["a", "b"], ["a", "b"], [nil, nil], 2], ["ann", "bob"], ["ann"], [["ann", true], ["bob", false]], [1, 2], "raised"]
raise got.inspect unless got == want
puts "pluck rows passed"
"#;
