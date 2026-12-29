//! `attribute` with a `default:` over a column of another literal's type, of nil and of an enum, and a `:text` attribute no
//! column backs. A default is a new record's alone. Expected values: Rails 8.1.4.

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
    t.float "rate"
    t.integer "unit", default: 1
    t.integer "state", default: 1, null: false
    t.string "kind", default: "k"
  end
end
"##;

const LOAN: &str = r##"class Loan < ApplicationRecord
  attribute :rate, default: 1
  attribute :unit, default: nil
  attribute :state, :integer, default: 2
  attribute :kind, default: nil
  attribute :reason, :text, default: nil
  attribute :note, :text, default: ""
  enum :state, { open: 1, closed: 2 }
end
"##;

const DESK: &str = r##"class Desk
  def self.show(loan) = [loan.rate, loan.unit, loan.state, loan.kind, loan.reason, loan.note]

  def self.fresh = show(Loan.new)

  def self.saved
    loan = Loan.create!
    show(Loan.find(loan.id))
  end

  def self.given = show(Loan.new(rate: 2.5, unit: 3, state: :open, kind: "x", reason: 5, note: "n"))

  def self.closed = [Loan.new.closed?, Loan.where(state: :closed).count]
end
"##;

pub const SCRIPT: &str = r##"got = [Desk.fresh, Desk.saved, Desk.given, Desk.closed]
want = [[1.0, nil, "closed", nil, nil, ""], [1.0, nil, "closed", nil, nil, ""], [2.5, 3, "open", "x", "5", "n"], [true, 1]]
raise got.inspect unless got == want
puts "attribute defaults passed"
"##;
