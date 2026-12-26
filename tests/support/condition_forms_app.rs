//! `if:` and `unless:` of a validation or a callback, as a Proc given the record (`Proc.new { |r| … }`, `proc { |r| … }`)
//! and as an array. The validation or the callback was dropped. The expected values are Active Record 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "entries", force: :cascade do |t|
    t.string "title"
    t.string "kind"
    t.integer "size", default: 0
  end
end
"##;

const ENTRY: &str = r##"class Entry < ApplicationRecord
  validates :title, presence: true, if: Proc.new { |entry| entry.kind == "named" }
  validates :title, length: { maximum: 3, if: proc { |entry| entry.short? } }
  validates :size, numericality: { greater_than: 0 }, if: [:sized?, -> { size < 10 }]
  validates :kind, presence: true, unless: [:sized?, proc { |entry| entry.title == "free" }]
  before_save :stamp, if: Proc.new { |entry| entry.new_record? && entry.kind == "stamped" }
  after_save :count_up, if: [:sized?, proc { size > 1 }], unless: :short?

  validates :size, absence: true, if: proc { |entry| entry.kind == "defined" && defined?(entry.kind) }

  def short? = kind == "short"

  def sized? = kind == "sized"

  def stamp
    self.title = "stamped"
  end

  def count_up
    self.size += 100
  end

  def self.errors_of(title, kind, size = 0)
    entry = new(title: title, kind: kind, size: size)
    entry.valid?
    entry.errors.full_messages
  end

  def self.saved(title, kind, size = 0)
    entry = create!(title: title, kind: kind, size: size)
    [entry.title, entry.size]
  end
end
"##;

pub const SCRIPT: &str = r##"def same(label, got, want)
  raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
end

same "Proc.new", Entry.errors_of("", "named"), ["Title can't be blank"]
same "Proc.new, not held", Entry.errors_of("", "other"), []
same "proc in the rule", Entry.errors_of("long", "short"), ["Title is too long (maximum is 3 characters)"]
same "proc in the rule, not held", Entry.errors_of("long", "other"), []
same "every one of an array", Entry.errors_of("a", "sized", 0), ["Size must be greater than 0"]
same "one of an array fails", [Entry.errors_of("a", "sized", 50), Entry.errors_of("a", "other", 0)], [[], []]
same "none of an unless array", Entry.errors_of("a", nil), ["Kind can't be blank"]
same "one of an unless array", Entry.errors_of("free", nil), []
same "a callback", [Entry.saved("a", "stamped"), Entry.saved("a", "other")], [["stamped", 0], ["a", 0]]
same "a callback with an array", [Entry.saved("a", "sized", 2), Entry.saved("a", "sized", 1), Entry.saved("a", "other", 2)], [["a", 102], ["a", 1], ["a", 2]]
same "defined? of the record", Entry.errors_of("a", "defined", 4), ["Size must be blank"]
puts "conditions passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/entry.rb", ENTRY)
}
