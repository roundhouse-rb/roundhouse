# file app/models/application_record.rb
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
# file app/models/item.rb
class Item < ApplicationRecord
  attr_accessor :halt
  before_validation { note("bv") }
  after_validation { note("av") }
  before_save { note("bs"); throw :abort if halt }
  after_save { note("as") }
  before_create { note("bc") }
  after_create { note("ac") }
  before_update { note("bu") }
  after_update(if: -> { n == 1 }) { note("au") }
  before_destroy { note("bd") }
  after_destroy { note("ad") }

  def notes = @notes ||= []
  def note(text) = notes << text

  def taken
    text = notes.join(" ")
    notes.clear
    text
  end
end
# file app/models/special_item.rb
class SpecialItem < Item
  self.table_name = "items"
  def note(text) = super("#{text}!")
end
# file app/models/loud_item.rb
class LoudItem < ApplicationRecord
  self.table_name = "items"
  def read_attribute(name) = "#{_read_attribute(name.to_s)}!"
end
# file app/models/runner.rb
class Runner
  def self.told
    yield.inspect
  rescue StandardError => e
    "#{e.class}: #{e.message}"
  end

  def self.asked
    item = Item.new(name: "a", n: 1)
    special = SpecialItem.new(name: "s", n: 2)
    row = Item.create!(name: "row", n: 5)
    [
      told { [item.run_callbacks(:save) { item.note("B"); "saved" }, item.taken] },
      told { [item.run_callbacks(:create) { item.note("B"); 1 }, item.taken] },
      told { [item.run_callbacks(:update) { item.note("B"); 2 }, item.taken] },
      told { [special.run_callbacks(:update) { special.note("B"); 2 }, special.taken] },
      told { [item.run_callbacks(:destroy) { item.note("B"); 3 }, item.taken] },
      told { [item.run_callbacks(:validation) { item.note("B"); 4 }, item.taken] },
      told { [item.run_callbacks(:save), item.taken] },
      told { [item.run_callbacks(:save) { item.note("B"); false }, item.taken] },
      told { [item.run_callbacks(:destroy) { item.note("B"); false }, item.taken] },
      told { [item.run_callbacks(:validation) { item.note("B"); false }, item.taken] },
      told { [item.run_callbacks(:save) { item.note("B"); nil }, item.taken] },
      told { item.halt = true; [item.run_callbacks(:save) { item.note("B"); 1 }, item.taken] },
      told { [catch(:abort) { item.run_callbacks(:save) { item.note("B"); throw :abort, "thrown" } }, item.taken] },
      told { [special.run_callbacks(:save) { true }, special.taken] },
      told { [item, special].each { |i| i.run_callbacks(:save) { true } }.map(&:taken) },
      told { [item.persisted?, Item.count] },
      told { [row._read_attribute("n"), row._read_attribute("name"), row._read_attribute("zz"), row._read_attribute(:n)] },
      told { loud = LoudItem.find(row.id); [loud._read_attribute("name"), loud.read_attribute(:name)] },
      told { row._read_attribute("zz") { |name| "no #{name}" } },
      told { part = Item.select(:id, :name).first; [part._read_attribute("n") { |name| "no #{name}" }, part._read_attribute("n"), part._read_attribute("name") { "unused" }] },
      told { row.update!(at: Time.utc(2025, 1, 2, 3, 4, 5), day: Date.new(2025, 1, 2), flag: true); got = Item.find(row.id); at = got._read_attribute("at"); [at.year, at.hour, got._read_attribute("day") == Date.new(2025, 1, 2), got._read_attribute("flag"), got._read_attribute("price")] },
      told { %w[n name none].map { |name| row._read_attribute(name) } }
    ]
  end
end
