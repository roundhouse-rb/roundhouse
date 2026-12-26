//! Records built on a has_many are saved before the owner's `after_create` and `after_update` that stand below it, as Rails
//! registers them. They were saved with the `after_save` callbacks, so an `after_create` that reads them found none.
//! The expected values are Active Record 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "orders", force: :cascade do |t|
    t.string "code"
  end
  create_table "lines", force: :cascade do |t|
    t.integer "order_id"
    t.string "sku"
  end
end
"##;

const ORDER: &str = r##"class Order < ApplicationRecord
  before_create { Trace.add("before_create") }
  after_create { Trace.add("above #{Line.count}") }
  has_many :lines
  after_create { Trace.add("below #{Line.where(order_id: id).count}") }
  after_update :note
  after_save { Trace.add("saved #{Line.count}") }

  def note
    Trace.add("updated #{lines.map { |line| line.new_record? }.inspect}")
  end

  def self.place(code, sku)
    order = new(code: code)
    order.lines.build(sku: sku)
    order.save!
    order
  end

  def self.extend_with(id, sku)
    order = find(id)
    order.lines.build(sku: sku)
    order.code = "changed"
    order.save!
  end
end
"##;

const LINE: &str = "class Line < ApplicationRecord\n  belongs_to :order\n  after_create { Trace.add(\"line #{sku}\") }\nend\n";

const TRACE: &str = "class Trace\n  LINES = []\n\n  def self.add(line) = LINES << line\n\n  def self.taken\n    out = LINES.map { |line| line }\n    LINES.clear\n    out\n  end\nend\n";

pub const SCRIPT: &str = r##"order = Order.place("x", "a")
got = Trace.taken
raise got.inspect unless got == ["before_create", "above 0", "line a", "below 1", "saved 1"]
Order.extend_with(order.id, "b")
got = Trace.taken
raise got.inspect unless got == ["line b", "updated [false, false]", "saved 2"]
puts "autosave order passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/order.rb", ORDER)
        .write("app/models/line.rb", LINE)
        .write("app/models/trace.rb", TRACE)
}
