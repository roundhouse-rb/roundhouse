//! `pluck`, `pick` and a grouped calculation answer an enum column by its label, as the record's reader does. They answered
//! the stored value. The expected values are Active Record 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "tickets", force: :cascade do |t|
    t.string "name"
    t.integer "status", default: 0, null: false
    t.string "kind"
    t.integer "level"
    t.integer "points", default: 1
  end
end
"##;

const TICKET: &str = r##"class Ticket < ApplicationRecord
  enum :status, { open: 0, done: 1, gone: 2 }
  enum :kind, { big: "b", small: "s" }, prefix: true
  enum :level, { unknown: nil, high: 9 }, prefix: true

  def self.answers
    [
      order(:id).pluck(:status),
      where.not(status: :open).order(:id).pluck(:status),
      order(:id).pluck(:id, :status, :kind, :level),
      order(:id).pluck("tickets.status"),
      order(:id).pick(:status),
      where(name: "none").pick(:status),
      distinct.pluck(:status).sort,
      group(:status).count,
      group(:status, :kind).count,
      group(:status).sum(:points),
      group(:status).maximum(:points),
      group(:kind).count(:id),
      order(:id).pluck(:points),
      pluck(:status).tally,
      group(:kind, :status).maximum(:points),
      group(:status).group(:kind).sum(:points),
    ]
  end
end
"##;

pub const SCRIPT: &str = r##"Ticket.create!(id: 1, name: "a")
Ticket.create!(id: 2, name: "b", status: :done, kind: :big, points: 2, level: :high)
Ticket.create!(id: 3, name: "c", status: :gone, points: 3)
Ticket.create!(id: 4, name: "d", status: :done, kind: :small, points: 4)
want = [
  ["open", "done", "gone", "done"],
  ["done", "gone", "done"],
  [[1, "open", nil, "unknown"], [2, "done", "big", "high"], [3, "gone", nil, "unknown"], [4, "done", "small", "unknown"]],
  ["open", "done", "gone", "done"],
  "open",
  nil,
  ["done", "gone", "open"],
  { "open" => 1, "done" => 2, "gone" => 1 },
  { ["open", nil] => 1, ["done", "big"] => 1, ["gone", nil] => 1, ["done", "small"] => 1 },
  { "open" => 1, "done" => 6, "gone" => 3 },
  { "open" => 1, "done" => 4, "gone" => 3 },
  { nil => 2, "big" => 1, "small" => 1 },
  [1, 2, 3, 4],
  { "open" => 1, "done" => 2, "gone" => 1 },
  { [nil, "open"] => 1, [nil, "gone"] => 3, ["big", "done"] => 2, ["small", "done"] => 4 },
  { ["open", nil] => 1, ["gone", nil] => 3, ["done", "big"] => 2, ["done", "small"] => 4 },
]
Ticket.answers.each_with_index do |got, i|
  raise "#{i}: #{got.inspect}, not #{want[i].inspect}" unless got == want[i]
end
puts "enum values passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/ticket.rb", TICKET)
}
