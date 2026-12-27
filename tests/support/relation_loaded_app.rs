//! A relation's `loaded?`, which none answered, and `reload`, which left the rows to the next read: a row written between
//! the two was in them. Beside them, `touch` of the columns it names. The answers are Rails 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "users", force: :cascade do |t|
    t.string "name"
    t.datetime "seen_at"
    t.datetime "read_at"
    t.timestamps
  end
  create_table "items", force: :cascade do |t|
    t.integer "user_id"
    t.string "name"
    t.timestamps
  end
end
"##;

const USER: &str = r##"class User < ApplicationRecord
  has_many :items
  after_touch { self.name = "touched" }
end
"##;

const ITEM: &str = r##"class Item < ApplicationRecord
  belongs_to :user, touch: :seen_at, optional: true
end
"##;

const PROBE: &str = r##"class Probe
  OLD = Time.utc(2020, 1, 1)

  def self.fresh(user) = [user.seen_at, user.read_at, user.updated_at].map { |t| t.nil? ? nil : t > OLD }

  def self.run
    out = []
    u = User.create!(name: "u")
    u.update_columns(updated_at: OLD)
    out << ["one", u.touch(:seen_at), fresh(u), fresh(User.find(u.id)), u.changed?, u.name].inspect
    u.update_columns(updated_at: OLD, seen_at: OLD)
    out << ["two", u.touch(:seen_at, :read_at), fresh(User.find(u.id))].inspect
    u.update_columns(updated_at: OLD, seen_at: OLD, read_at: OLD)
    out << ["none", u.touch, fresh(User.find(u.id))].inspect
    u.update_columns(updated_at: OLD, seen_at: OLD)
    item = Item.create!(user: u, name: "i")
    out << ["belongs_to", fresh(User.find(u.id))].inspect
    u.update_columns(updated_at: OLD, seen_at: OLD)
    item.touch
    out << ["passed on", fresh(User.find(u.id))].inspect
    users = User.where(id: u.id)
    out << ["loaded?", users.loaded? ? 1 : 0, users.to_a.size, users.loaded?, users.reset.loaded? ? 1 : 0].inspect
    User.create!(name: "v")
    all = User.order(:id)
    all.load
    User.create!(name: "w")
    out << ["reload", all.size, all.reload.size, all.loaded?].inspect
    again = User.order(:id).reload
    User.create!(name: "x")
    out << ["read at once", again.size, again.loaded?].inspect
    names = u.items.map(&:name)
    Item.create!(user_id: u.id, name: "j")
    out << ["an association", names, u.items.reload.size, u.items.reload.map(&:name)].inspect
    out
  end
end
"##;

pub const SCRIPT: &str = "puts Probe.run\n";

pub const ANSWERS: &str = r##"["one", true, [true, nil, true], [true, nil, true], true, "touched"]
["two", true, [true, true, true]]
["none", true, [false, false, true]]
["belongs_to", [true, false, true]]
["passed on", [true, false, true]]
["loaded?", 0, 1, true, 0]
["reload", 2, 3, true]
["read at once", 3, true]
["an association", ["i"], 2, ["i", "j"]]
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/user.rb", USER)
        .write("app/models/item.rb", ITEM)
        .write("app/models/probe.rb", PROBE)
}
