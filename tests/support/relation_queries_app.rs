//! Rails' relation methods that raised NoMethodError with no error from `check`: `average`, `reverse_order`, `rewhere`,
//! `take(n)`, `second` to `fifth` on the class, and a record's `toggle` and `toggle!`. The expected values are Active
//! Record 8.1.4's on SQLite.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "gadgets", force: :cascade do |t|
    t.string "name"
    t.integer "size"
    t.boolean "live", default: true
    t.integer "shelf_id"
  end
  create_table "shelves", force: :cascade do |t|
    t.string "label"
    t.boolean "hidden", default: false
  end
end
"##;

const GADGET: &str = r##"class Gadget < ApplicationRecord
  belongs_to :shelf, optional: true
  validates :name, presence: true
  scope :live, -> { where(live: true) }

  def self.queries
    [
      [average(:size).to_f, live.average(:size).to_f, where(name: "none").average(:size), Gadget.none.average(:size)],
      [order(:name).reverse_order.pluck(:name), order(size: :desc, name: :asc).reverse_order.pluck(:name), Gadget.all.reverse_order.ids],
      [where(live: true, size: 1).rewhere(size: 3).pluck(:name), where(size: 1).rewhere(name: "b").pluck(:name)],
      [order(:id).take(2).map(&:name), Gadget.take(2).size, where(size: 3).take(5).map(&:name), Gadget.take(0)],
      [limit(0).average(:size), offset(1).average(:size)],
      [where(gadgets: { size: 1 }).rewhere(gadgets: { size: 2 }).pluck(:name), where("gadgets.size": 1).rewhere("gadgets.size": 2).pluck(:name)],
      [Gadget.second.name, Gadget.third.name, Gadget.fourth.name, Gadget.fifth],
    ]
  end

  def self.toggled(id)
    gadget = find(id)
    gadget.toggle(:live)
    unsaved = [gadget.live, find(id).live]
    gadget.reload.toggle!(:live)
    [unsaved, find(id).live, gadget.live?]
  end
end
"##;

const SHELF: &str = "class Shelf < ApplicationRecord\n  has_many :gadgets\n  default_scope { where(hidden: false) }\n\n  def self.relabeled = where(label: \"s\").rewhere(label: \"t\").pluck(:label, :hidden)\n\n  def mean = gadgets.average(:size).to_f\n\n  def reversed = gadgets.reverse_order.map(&:id)\nend\n";

pub const SCRIPT: &str = r##"shelf = Shelf.create!(label: "s")
[["a", 1, true, shelf.id], ["b", 2, true, nil], ["c", 3, false, shelf.id], ["d", 3, true, nil]].each do |name, size, live, shelf_id|
  Gadget.create!(name: name, size: size, live: live, shelf_id: shelf_id)
end
want = [
  [2.25, 2.0, nil, nil], [%w[d c b a], %w[a b d c], [4, 3, 2, 1]], [["d"], []], [%w[a b], 2, %w[c d], []],
  [nil, nil], [["b"], ["b"]], ["b", "c", "d", nil],
]
got = Gadget.queries
want.each_with_index { |value, i| raise "#{i}: want #{value.inspect}, got #{got[i].inspect}" unless got[i] == value }
raise "toggled #{Gadget.toggled(1)}" unless Gadget.toggled(2) == [[false, true], false, false]
raise "mean #{shelf.mean}" unless shelf.mean == 2.0
raise "reversed #{shelf.reversed}" unless shelf.reversed == [3, 1]
Shelf.create!(label: "t")
Shelf.create!(label: "t", hidden: true)
raise "relabeled #{Shelf.relabeled}" unless Shelf.relabeled == [["t", false]]
puts "relation queries passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/gadget.rb", GADGET)
        .write("app/models/shelf.rb", SHELF)
}
