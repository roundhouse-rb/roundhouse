//! `increment!` and `decrement!` with `touch:`: the row's own value moves, so another writer's count is kept, its timestamps
//! move, and the record keeps its other changes and its `saved_changes`. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/shop.rb", SHOP)
}

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table "shops" do |t|
    t.integer "n"
    t.string "name"
    t.datetime "seen_at"
    t.integer "lock_version", default: 0
    t.datetime "updated_at"
  end
end
"#;

const SHOP: &str = r#"class Shop < ApplicationRecord
  SEEN = []
  after_touch { SEEN << "touch" }
  after_save { SEEN << "save" }
  after_commit { SEEN << "commit" }

  def visit = increment!(:n, touch: true)
  def leave = decrement!(:n, touch: true)

  def self.row(id)
    shop = find(id)
    [shop.n, shop.name, shop.seen_at.nil?, shop.updated_at.year > 2020, shop.lock_version]
  end

  def self.lines
    id = create!(name: "a", updated_at: Time.utc(2020)).id
    SEEN.clear
    shop = find(id)
    shop.name = "p"
    same = shop.visit.equal?(shop)
    lines = [same, row(id), shop.n, shop.updated_at.year, shop.changed, shop.saved_changes, shop.lock_version, SEEN.dup]
    behind = find(id)
    where(id: id).update_all(n: 10)
    behind.leave
    lines << row(id) << behind.n
    owed = find(id)
    owed.n = 10
    where(id: id).update_all(n: 20)
    owed.leave
    lines << row(id) << owed.n << owed.changed
    named = find(id)
    named.decrement!(:n, 2, touch: :seen_at)
    lines << row(id) << named.seen_at.nil?
    find(id).increment!(:n, 3, touch: [:seen_at, :updated_at])
    find(id).increment!(:n, touch: false)
    lines << row(id)
  end
end
"#;

pub const SCRIPT: &str = r#"got = Shop.lines
want = [
  true, [1, "a", true, true, 1], 1, 2020, ["name"], {}, 1, ["touch"],
  [9, "a", true, true, 3], 0,
  [20, "a", true, true, 5], 9, [],
  [18, "a", false, true, 6], true,
  [22, "a", false, true, 8]
]
raise got.inspect unless got == want
puts "increment touch passed"
"#;
