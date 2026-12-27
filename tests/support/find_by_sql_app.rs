//! `find_by_sql`, which no model answered, and a Set as a condition's value, which matched no row. The expected values are Rails 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "statuses", force: :cascade do |t|
    t.string "text"
    t.integer "in_reply_to_id"
    t.boolean "hidden", default: false, null: false
    t.datetime "posted_at"
  end
end
"##;

const STATUS: &str = r##"class Status < ApplicationRecord
  def ancestors(limit)
    Status.find_by_sql([<<~SQL.squish, id: in_reply_to_id, limit: limit])
      WITH RECURSIVE tree(id, in_reply_to_id, depth) AS (
        SELECT id, in_reply_to_id, 0 FROM statuses WHERE id = :id
        UNION ALL
        SELECT statuses.id, statuses.in_reply_to_id, depth + 1
        FROM tree JOIN statuses ON statuses.id = tree.in_reply_to_id
      )
      SELECT statuses.* FROM statuses JOIN tree ON tree.id = statuses.id ORDER BY depth LIMIT :limit
    SQL
  end

  def self.saying(text) = find_by_sql(["SELECT * FROM statuses WHERE text = ? ORDER BY id", text])
end
"##;

const PROBE: &str = r##"module Probe
  def self.same(label, got, want)
    raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
  end

  def self.run
    first = Status.create!(text: "it's one", posted_at: Time.utc(2026, 1, 2, 3))
    second = Status.create!(text: "two", in_reply_to_id: first.id, hidden: true)
    third = Status.create!(text: "three", in_reply_to_id: second.id)
    same "a string", Status.find_by_sql("SELECT * FROM statuses ORDER BY id DESC").map(&:text), ["three", "two", "it's one"]
    same "a class method's", Status.saying("it's one").map(&:id), [first.id]
    same "named values", third.ancestors(5).map(&:text), ["two", "it's one"]
    same "a limit", third.ancestors(1).map(&:text), ["two"]
    row = Status.find_by_sql(["SELECT * FROM statuses WHERE id IN (?)", [first.id, second.id]]).last
    same "a list, and the columns' types", [row.id, row.hidden, row.in_reply_to_id, row.persisted?], [second.id, true, first.id, true]
    same "a time", Status.saying("it's one").first.posted_at, Time.utc(2026, 1, 2, 3)
    row.update!(text: "changed")
    same "a write", second.reload.text, "changed"
    same "some columns", Status.find_by_sql("SELECT id, text FROM statuses ORDER BY id").first.text, "it's one"
    same "on a relation", Status.where(hidden: true).find_by_sql("SELECT * FROM statuses").size, 3
    seen = []
    Status.find_by_sql("SELECT * FROM statuses ORDER BY id") { |status| seen << status.id }
    same "a block", seen, [first.id, second.id, third.id]
    texts = Set.new(["two", "three", "changed"])
    same "a Set", [Status.where(text: texts).order(:id).map(&:id), Status.where.not(text: texts).map(&:id)], [[second.id, third.id], [first.id]]
    same "an empty Set", [Status.where(id: Set.new).count, Status.where(id: Set.new).to_a], [0, []]
    same "a Set in SQL", [Status.where("text IN (?)", texts).count, Status.where("text IN (:t)", t: texts).count, Status.find_by_sql(["SELECT * FROM statuses WHERE text IN (?)", texts]).size], [2, 2, 2]
    same "no rows", Status.find_by_sql("SELECT * FROM statuses WHERE id = 0"), []
    "statements passed"
  end
end
"##;

pub const SCRIPT: &str = "puts Probe.run\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/status.rb", STATUS)
        .write("app/models/probe.rb", PROBE)
}
