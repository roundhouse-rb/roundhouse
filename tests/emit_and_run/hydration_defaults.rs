//! A record loaded from the database takes its columns from the row
//! alone, as Rails loads one without its constructor: the synthesized
//! `initialize` does not first write each column's default for the
//! hydration factory to overwrite. A loaded record holds the row's values
//! (a NULL, a value other than the schema default, a timestamp), reads as
//! unchanged, persisted and valid, and reads its has_many; a record built
//! with `new` still takes every default.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##,
        )
        .write(
            "app/models/item.rb",
            "class Item < ApplicationRecord\n  has_many :parts\nend\n",
        )
        .write(
            "app/models/part.rb",
            "class Part < ApplicationRecord\n  belongs_to :item\nend\n",
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "items", force: :cascade do |t|
    t.string "title", null: false
    t.string "note"
    t.integer "count", default: 5, null: false
    t.datetime "published_at"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
  create_table "parts", force: :cascade do |t|
    t.integer "item_id"
  end
  create_table "crates", force: :cascade do |t|
    t.string "type"
    t.string "title", null: false
  end
  create_table "bins", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "pots", force: :cascade do |t|
    t.string "title", null: false
  end
  create_table "cards", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "tags", force: :cascade do |t|
    t.string "title", null: false
  end
  create_table "notes", force: :cascade do |t|
    t.string "title", null: false
  end
  create_table "sacks", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "docs", force: :cascade do |t|
    t.string "title", null: false
    t.string "slug", null: false
  end
  create_table "lamps", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "lanterns", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "candles", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "torches", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "wicks", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "jars", force: :cascade do |t|
    t.integer "weight", default: 0, null: false
    t.string "title", null: false
  end
  create_table "vases", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
  create_table "urns", force: :cascade do |t|
    t.string "title", null: false
    t.integer "weight", default: 0, null: false
  end
end
"##,
        )
}

/// Models where app code runs inside construction or hydration: a loaded
/// record of each keeps the column defaults, as before, so that code sees
/// what it saw. An STI subclass and a prepended Concern whose `initialize`
/// reads a column after `super`; a prepended Concern whose writer reads a
/// later column; under bases of their own, a plain
/// subclass's writer reading a later column and a plain subclass whose
/// included module's `initialize` reads a column (a class below the model
/// brings app code in by its methods or by what it mixes in); a writer
/// defined by an extended module's method the class body calls, reading a
/// later column; a Concern prepended from an initializer; a model whose
/// class-side `new` is the app's (its own, in `class << self`, from a
/// concern's `class_methods`, from an abstract parent, or one that writes
/// into its `attrs`), which a loaded record still goes through; a model with a
/// dynamic default scope, whose seed writes a column through an app writer
/// that reads another (a built record still takes the scope's value); a
/// model that aliases `initialize` to a method of no arguments, and one that
/// aliases a writer to a method reading a later column (each loaded from a
/// row a plain class on the same table wrote); and a built record whose app
/// writer derives a later column, which the given value must still win.
fn with_app_code() -> emit_and_run::Overlay {
    app()
        .write("app/models/crate.rb", "class Crate < ApplicationRecord\nend\n")
        .write("app/models/fragile.rb", "class Fragile < Crate\n  def initialize(attrs = {})\n    super(attrs)\n    @seen = title.strip\n  end\n\n  def seen\n    @seen\n  end\nend\n")
        .write("app/models/concerns/stamp.rb", "module Stamp\n  extend ActiveSupport::Concern\n\n  def initialize(attrs = {})\n    super(attrs)\n    @stamp = title.strip\n  end\n\n  def stamp\n    @stamp\n  end\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\n  prepend Stamp\nend\n")
        .write("app/models/concerns/weighty.rb", "module Weighty\n  extend ActiveSupport::Concern\n\n  def title=(value)\n    @heft = (weight || -1) + 1\n    super\n  end\n\n  def heft\n    @heft\n  end\nend\n")
        .write("app/models/sack.rb", "class Sack < ApplicationRecord\n  prepend Weighty\nend\n")
        .write("app/models/doc.rb", "class Doc < ApplicationRecord\n  def title=(value)\n    self.slug = value.downcase\n    @title = value\n  end\nend\n")
        .write("app/models/bin.rb", "class Bin < ApplicationRecord\nend\n")
        .write("app/models/heavy.rb", "class Heavy < Bin\n  def title=(value)\n    @heft = (weight || -1) + 1\n    super\n  end\n\n  def heft\n    @heft\n  end\nend\n")
        .write("app/models/concerns/weighing.rb", "module Weighing\n  def weigh_on_title\n    define_method(:title=) do |value|\n      @heft = (weight || -1) + 1\n      @title = value\n    end\n  end\nend\n")
        .write("app/models/card.rb", "class Card < ApplicationRecord\n  extend Weighing\n  weigh_on_title\nend\n")
        .write("app/models/pot.rb", "class Pot < ApplicationRecord\nend\n")
        .write("app/models/concerns/sealing.rb", "module Sealing\n  def initialize(attrs = {})\n    super(attrs)\n    @seal = title.strip\n  end\nend\n")
        .write("app/models/lid.rb", "class Lid < Pot\n  include Sealing\nend\n")
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\nend\n")
        .write("config/initializers/stamp_tags.rb", "Rails.application.config.to_prepare do\n  Tag.prepend(Stamp)\nend\n")
        .write("app/models/lamp.rb", "class Lamp < ApplicationRecord\n  def self.new\n    super\n  end\nend\n")
        .write("app/models/lantern.rb", "class Lantern < ApplicationRecord\n  class << self\n    def new\n      super\n    end\n  end\nend\n")
        .write("app/models/concerns/lit.rb", "module Lit\n  extend ActiveSupport::Concern\n\n  class_methods do\n    def new\n      super\n    end\n  end\nend\n")
        .write("app/models/candle.rb", "class Candle < ApplicationRecord\n  include Lit\nend\n")
        .write("app/models/fitting.rb", "class Fitting < ApplicationRecord\n  self.abstract_class = true\n\n  def self.new\n    super\n  end\nend\n")
        .write("app/models/torch.rb", "class Torch < Fitting\nend\n")
        .write("app/models/wick.rb", "class Wick < ApplicationRecord\n  def self.new(attrs = {})\n    attrs[:title] ||= \"x\"\n    super(attrs)\n  end\nend\n")
        .write("app/models/current.rb", "class Current < ActiveSupport::CurrentAttributes\n  attribute :shelf\nend\n")
        .write("app/models/jar.rb", "class Jar < ApplicationRecord\n  default_scope { where(title: Current.shelf) }\n\n  def title=(value)\n    @heft = weight + 1\n    super\n  end\nend\n")
        .write("app/models/vase.rb", "class Vase < ApplicationRecord\n  def setup\n    @title = \"\"\n  end\n  alias initialize setup\nend\n")
        .write("app/models/jug.rb", "class Jug < ApplicationRecord\n  self.table_name = \"vases\"\nend\n")
        .write("app/models/urn.rb", "class Urn < ApplicationRecord\n  def assign_title(value)\n    @title = value\n    @heft = weight + 1 unless value.empty?\n  end\n  alias title= assign_title\n\n  def heft\n    @heft\n  end\nend\n")
        .write("app/models/ewer.rb", "class Ewer < ApplicationRecord\n  self.table_name = \"urns\"\nend\n")
}

const APP_CODE: &str = r##"
check("a built record's given value wins", Doc.new(title: "T", slug: "given").slug == "given")
fragile = Crate.create!(title: "f", type: "Fragile")
loaded = Crate.where(id: fragile.id).to_a.first
puts "PROBE class=#{loaded.class} title=#{loaded.title.inspect} seen=#{loaded.respond_to?(:seen) ? loaded.seen.inspect : '-'}"
check("an STI subclass's initialize", loaded.is_a?(Fragile) && loaded.title == "f" && loaded.seen == "")
note = Note.create!(title: "n")
check("a prepended initialize", Note.where(id: note.id).to_a.first.stamp == "")
sack = Sack.create!(title: "s", weight: 4)
check("a prepended writer", Sack.where(id: sack.id).to_a.first.heft == 1)
heavy = Heavy.create!(title: "h", weight: 4)
check("a plain subclass's writer", Heavy.where(id: heavy.id).to_a.first.heft == 1)
lid = Lid.create!(title: "l")
check("a plain subclass's included initialize", Lid.where(id: lid.id).to_a.first.instance_variable_get(:@seal) == "")
card = Card.create!(title: "c", weight: 4)
check("a writer a class-body call defines", Card.where(id: card.id).to_a.first.instance_variable_get(:@heft) == 1)
tag = Tag.create!(title: "t")
check("an initializer's prepend", Tag.where(id: tag.id).to_a.first.stamp == "")
Current.shelf = "j"
jar = Jar.create!(title: "j", weight: 4)
loaded_jar = Jar.where(id: jar.id).to_a.first
check("a dynamic default scope whose column's writer reads another", loaded_jar.title == "j" && loaded_jar.weight == 4)
check("a built record still takes the dynamic default scope's value", Jar.new.title == "j")
[[Lamp, "its own self.new"], [Lantern, "a class << self new"], [Candle, "a concern's class_methods new"],
 [Torch, "an abstract parent's self.new"], [Wick, "a self.new that writes into its attrs"]].each do |klass, label|
  built = klass.new
  built.title = "m"
  built.weight = 3
  built.save!
  loaded = klass.where(id: built.id).to_a.first
  check("a class-side new: #{label}", loaded.title == "m" && loaded.weight == 3)
end
jug = Jug.create!(title: "v", weight: 2)
loaded_vase = Vase.where(id: jug.id).to_a.first
check("an aliased initialize", loaded_vase.title == "v" && loaded_vase.weight == 2)
ewer = Ewer.create!(title: "u", weight: 4)
check("an aliased writer", Urn.where(id: ewer.id).to_a.first.heft == 1)
puts "probe passed"
"##;

#[test]
fn a_loaded_record_keeps_the_defaults_where_app_code_runs_in_its_construction_on_ruby() {
    let run = with_app_code().run_ruby(&format!(
        "def check(label, ok)\n  raise \"#{{label}}\" unless ok\nend\n{APP_CODE}"
    ));
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

const SCRIPT: &str = r##"
def check(label, ok)
  raise "loaded record: #{label}" unless ok
end
$title_writes = 0
Item.prepend(Module.new do
  def title=(value)
    $title_writes += 1
    super
  end
end)
built = Item.new
check("a built record takes the defaults", built.title == "" && built.count == 5 && built.note.nil? && built.new_record?)
id = Item.create!(title: "t", count: 7).id
Part.create!(item_id: id)
Part.create!(item_id: id)
$title_writes = 0
item = Item.where(id: id).to_a.first
writes = $title_writes
puts "PROBE title_writes=#{writes}"
check("row values", item.title == "t" && item.count == 7 && item.note.nil? && item.published_at.nil?)
check("a timestamp", !item.created_at.nil?)
check("unchanged", !item.changed? && item.changes_to_save.empty?)
check("persisted", item.persisted? && !item.new_record? && !item.destroyed?)
check("valid with no errors", item.errors.empty?)
check("a has_many reads its rows", item.parts.to_a.size == 2 && item.parts.map(&:item_id).uniq == [id])
found = Item.find(id)
check("find", found.title == "t" && found.count == 7 && !found.changed?)
picked = Item.select(:id, :title).where(id: id).to_a.first
check("a partial select", picked.title == "t")
# A loaded record has no key before the factory writes it: the key's
# writer, which keeps a loaded belongs_to target unless the key changes,
# must not ask the new Integer key whether it equals nil (a C call where
# YJIT compares two fixnums inline).
$integer_nil = 0
Integer.prepend(Module.new do
  def ==(other)
    $integer_nil += 1 if other.nil?
    super
  end
end)
parts = Part.where(item_id: id).to_a
compares = $integer_nil
puts "PROBE integer_nil_compares=#{compares}"
check("loading compares no Integer key with nil", compares == 0)
check("a loaded part's belongs_to is not loaded yet and reads its target", parts.size == 2 && parts.none?(&:item_loaded?) && parts.first.item.id == id)
kept = parts.first
kept.item
kept.item_id = id
check("writing the key a loaded target has keeps it", kept.item_loaded?)
kept.item_id = 0
check("writing another key drops it", !kept.item_loaded?)
keyless = Part.new
check("a part with no key reads no target, and holds that answer", keyless.item.nil? && keyless.item_loaded?)
keyless.item_id = nil
check("writing no key again keeps that answer", keyless.item_loaded?)
keyless.item_id = id
check("writing its first key drops it", !keyless.item_loaded? && keyless.item.id == id)
far = Part.new
far.item_id = 2**62
check("a key no item has reads no target, and holds that answer", far.item.nil? && far.item_loaded?)
far.item_id = 2**62
check("writing an equal key that is another object keeps that answer", far.item_loaded?)
raise "loading wrote the title #{writes} times, want 1 (the row's)" unless writes == 1
puts "probe passed"
"##;

#[test]
fn a_loaded_record_takes_its_columns_from_the_row_alone_on_ruby() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
