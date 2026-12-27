//! What `touch` leaves in `saved_changes`, in `after_touch` and after it. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\n  create_table \"shops\" do |t|\n    t.string \"name\"\n    t.datetime \"visited_at\"\n    t.datetime \"updated_at\"\n  end\n  create_table \"items\" do |t|\n    t.integer \"shop_id\"\n    t.string \"label\"\n  end\n  create_table \"tags\" do |t|\n    t.integer \"shop_id\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\n  belongs_to :shop, touch: :visited_at\nend\n")
        .write("app/models/item.rb", "class Item < ApplicationRecord\n  belongs_to :shop, touch: true\nend\n")
        .write(
            "app/models/shop.rb",
            r#"class Shop < ApplicationRecord
  has_many :items
  has_many :tags
  attr_accessor :boom, :touches
  after_touch { raise "boom" if boom }
  after_touch { SEEN << [saved_changes.keys.sort, previous_changes.keys.sort, saved_change_to_visited_at?, changes_to_save.keys] }
  SEEN = []

  def self.touched
    shop = create!(name: "a")
    shop.touch(:visited_at)
    was, now = shop.saved_changes["visited_at"]
    after = [was.nil?, now.nil?, shop.saved_changes.keys.sort, shop.saved_change_to_name?, shop.changed?, shop.previously_new_record?]
    shop.update!(name: "b")
    shop.touch
    touched = shop.saved_changes.keys
    shop.update!(name: "c")
    shop.items.create!(label: "x")
    shop.items.first.update!(label: "y")
    seen = SEEN.dup
    shop.tags.create!
    seen + [after, touched, shop.saved_changes.keys] + pairs
  end

  def touch
    self.touches = touches.to_i + 1
    super
  end

  # A column the select left out, touched and rolled back, then assigned nil: still written.
  def self.owed(id)
    part = select(:id, :name, :updated_at).find(id)
    transaction do
      part.touch(:visited_at)
      raise ActiveRecord::Rollback
    end
    before = find(id).visited_at.nil?
    part.visited_at = nil
    part.save!
    [before, find(id).visited_at.nil?]
  end

  # What each pair holds, and what a rollback leaves.
  def self.pairs
    shop = create!(name: "a", updated_at: Time.utc(2020, 1, 1))
    shop.updated_at = Time.utc(2021, 1, 1)
    shop.touch
    old, first = shop.saved_change_to_updated_at
    # By the text: a datetime in the changes is its stored text on Spinel.
    lines = [old.to_s[0, 4], first.to_s[0, 4] > "2021", shop.touches]
    shop.touch(:visited_at)
    lines << (shop.saved_change_to_updated_at.first == first)
    shop.update!(name: "b")
    shop.touch
    lines << shop.name_before_last_save << shop.touches
    shop.items.create!(label: "x")
    lines << shop.touches
    shop.name = "p"
    shop.touch(:visited_at)
    lines << find(shop.id).name << shop.changed
    shop.tags.create!
    lines << find(shop.id).name << shop.changed
    lines << owed(shop.id)
    shop.boom = true
    begin
      shop.touch
    rescue RuntimeError
      lines << shop.saved_changes.keys
    end
    lines
  end
end
"#,
        )
}

pub const SCRIPT: &str = r#"got = Shop.touched
want = [
  [["updated_at", "visited_at"], ["updated_at", "visited_at"], true, []],
  [["updated_at"], ["updated_at"], false, []],
  [["name", "updated_at"], ["name", "updated_at"], false, []],
  [["name", "updated_at"], ["name", "updated_at"], false, []],
  [true, false, ["updated_at", "visited_at"], false, false, true],
  ["updated_at"],
  ["name", "updated_at"],
  "2020", true, 1, true, "b", 2, 3, "b", ["name"], "b", ["name"], [false, true], []
]
raise got.inspect unless got == want
puts "touch passed"
"#;
