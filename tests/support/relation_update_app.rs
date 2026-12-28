//! `update` on a relation updates row by row, and `where!` changes the relation it is called on. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/loan.rb", LOAN)
        .write("app/models/desk.rb", DESK)
}

const SCHEMA: &str = r##"ActiveRecord::Schema.define(version: 1) do
  create_table "loans" do |t|
    t.string "title"
    t.integer "year"
    t.integer "saves"
  end
end
"##;

const LOAN: &str = r##"class Loan < ApplicationRecord
  validates :title, presence: true
  before_save { self.saves = saves.to_i + 1 }
end
"##;

const DESK: &str = r##"class Desk
  def initialize
    @asked = 0
  end

  def title
    @asked += 1
    "title #{@asked}"
  end

  def renamed
    rows = Loan.where("year > 2020").order(:id).update(title: title, year: 2030)
    [rows.map { |loan| [loan.title, loan.year, loan.saves] }, @asked, Loan.where(year: 2030).count]
  end

  def statement
    Loan.where(year: 2030).update(year: 2031)
    Loan.where(year: 2031).count
  end

  def refused
    rows = Loan.where(year: 2020).update(title: nil)
    [rows.map { |loan| loan.errors.size }, Loan.find_by(year: 2020).title]
  end

  def raised
    Loan.where(year: 2020).update!(title: nil)
    "saved"
  rescue ActiveRecord::RecordInvalid => e
    e.message
  end

  def in_order
    year = 2020
    Loan.where(year: year).update(title: (year = 2031; "first"))
    [Loan.where(title: "first").map(&:year), year]
  end

  def shadowed
    year = 2020
    Loan.where(title: "first").update(year: year, title: (year = 2032; "second"))
    Loan.where(title: "second").map(&:year)
  end

  def none = Loan.where(year: 1).update(title: "x")

  def narrowed
    loans = Loan.order(:id)
    ["year > 2000", "year < 2021"].each { |text| loans = loans.where!(text) }
    loans.where!("title LIKE ?", "a%")
    loans.map(&:title)
  end
end
"##;

pub const SCRIPT: &str = r##"[["a", 2020], ["b", 2021], ["c", 2022]].each { |title, year| Loan.create!(title: title, year: year) }
desk = Desk.new
got = [desk.narrowed, desk.renamed, desk.statement, desk.refused, desk.raised, desk.in_order, desk.shadowed, desk.none]
want = [["a"], [[["title 1", 2030, 2], ["title 1", 2030, 2]], 1, 2], 2, [[1], "a"], "Validation failed: Title can't be blank", [[2020], 2031], [2020], []]
raise got.inspect unless got == want
puts "relation update passed"
"##;
