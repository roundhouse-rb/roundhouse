//! Writes that reach the record through its own writers, and a Hash filled where a column was given it: what
//! `update_attribute`, `update` and nested attributes are given is saved. [`WRITES`] runs on Rails too.

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::emit_and_run::{Overlay, empty_app};

const COLUMNS: &str = "    t.integer \"room_id\"\n    t.string \"name\"\n    t.string \"nick\"\n    t.string \"type\"\n    t.decimal \"price\", precision: 8, scale: 2\n    t.datetime \"seen_at\"\n    t.json \"prefs\"\n    t.text \"notes\"\n    t.text \"tags\"\n    t.text \"marks\"\n    t.json \"extra\"\n";

const LAMP: &str = r#"class Lamp < ApplicationRecord
  belongs_to :room, optional: true
  store_accessor :prefs, :color, :level
  serialize :notes, coder: JSON
  serialize :tags, type: Array, coder: YAML
  serialize :marks, coder: BlankCoder
  attr_accessor :memo

  def nick=(value)
    super(value.to_s.upcase)
  end

  def both=(value)
    self.name = value
    self.memo = value
  end

  def clear
    given = { color: nil, memo: nil }
    update!(given)
  end

  def fill
    (self.prefs ||= {})["k"] = "v"
    notes = (self.notes ||= {})
    notes["k"] = "v"
    list << 1
  end

  def list = self.tags ||= []

  def mark
    marks = (self.marks ||= {})
    marks.class.name
  end

  def self.first_filled
    prefs = (Lamp.where(name: "first").first.prefs ||= {})
    prefs["k"] = "v"
    prefs
  end

  # Keeps an empty value as NULL.
  def extra=(value)
    super(value.presence)
  end

  def fill_extra
    (self.extra ||= {}).class.name
  end

  def self.filled_desk
    desk = DeskLamp.new(name: "desk")
    (desk.prefs ||= {})["k"] = "v"
    desk.save!
    Lamp.find(desk.id).prefs
  end

  def self.beside_own_local
    __rh_filled_1 = "mine"
    prefs = (Lamp.where(name: "own").first.prefs ||= {})
    prefs["k"] = "v"
    __rh_filled_1
  end

  def self.filled(lamp)
    (lamp.prefs ||= {})["k"] ||= "new"
    (lamp.prefs ||= { a: 1 })
    lamp.save!
    lamp.prefs
  end
end
"#;

const BASE: &str = r#"class ApplicationRecord < ActiveRecord::Base
  primary_abstract_class

  def remember(key, value)
    (self.prefs ||= {})[key] = value
  end
end
"#;

/// Writes an empty value as NULL.
const CODER: &str = r#"class BlankCoder
  def self.dump(value)
    value.nil? || value.empty? ? nil : value.to_json
  end

  def self.load(text)
    text.nil? ? nil : JSON.parse(text)
  end
end
"#;

/// No model, with an attribute named as one's column.
const SHADE: &str = r#"class Shade
  def prefs = @prefs

  def prefs=(value)
    @prefs = value.empty? ? nil : value
  end

  def fill
    prefs = (self.prefs ||= {})
    prefs.class.name
  end

  attr_writer :notes

  # Kept, though the reader has nil for an empty value.
  def notes = @notes.presence

  def note
    (self.notes ||= {})["k"] = "v"
    notes
  end

  class << self
    attr_accessor :tags
  end

  def self.tag
    (Shade.tags ||= []) << 1
    Shade.tags
  end
end
"#;

const ROOM: &str = r#"class Room < ApplicationRecord
  has_many :lamps
  has_one :spot, class_name: "Lamp"
  accepts_nested_attributes_for :lamps, :spot

  # One Hash given to several records is each one's own.
  def hang(names)
    given = {}
    names.each do |name|
      given["k"] = name
      lamps.build(name: name, prefs: given)
    end
    save!
  end
end
"#;

const WRITES: &str = r##"def check(name, got, wanted)
  raise "#{name}: #{got.inspect}" unless got == wanted
end

lamp = Lamp.create!(name: "a", prefs: { "k" => 1 })
check "update_attribute", lamp.update_attribute(:color, "red"), true
lamp.update_attribute("nick", "abc")
lamp.update_attribute(:both, "b")
check "memo", lamp.memo, "b"
found = Lamp.find(lamp.id)
check "saved", [found.prefs, found.nick, found.name], [{ "k" => 1, "color" => "red" }, "ABC", "b"]
unknown = begin
  lamp.update_attribute(:colour, "red")
rescue NoMethodError
  :refused
end
check "unknown", unknown, :refused

lamp.clear
check "nil", [Lamp.find(lamp.id).prefs, lamp.memo], [{ "k" => 1, "color" => nil }, nil]
lamp.memo = "m"
lamp.update(memo: nil)
check "nil by keyword", lamp.memo, nil

lamp.update(both: nil, name: "x")
check "in turn", [lamp.name, lamp.memo], ["x", nil]
lamp.update(name: "x", both: "y")
check "in turn, last", lamp.name, "y"
lamp.update(prefs: { "k" => 2 }, color: "red")
check "a Hash last", Lamp.find(lamp.id).prefs, { "k" => 2 }

room = Room.create!(title: "r")
child = Lamp.create!(room_id: room.id, name: "c", prefs: { "k" => 1 })
room.update!(lamps_attributes: [{ id: child.id, color: "blue", nick: "xyz" }])
child = Lamp.find(child.id)
check "nested", [child.prefs, child.nick], [{ "k" => 1, "color" => "blue" }, "XYZ"]
other = Room.create!(title: "o")
other.update!(spot_attributes: { name: "s", color: "red" })
other.update!(spot_attributes: { id: other.spot.id, color: "blue", level: 2 })
check "nested has_one", Lamp.find(other.spot.id).prefs, { "color" => "blue", "level" => 2 }
misspelt = begin
  room.update!(lamps_attributes: [{ id: child.id, colour: "red" }])
rescue ActiveModel::UnknownAttributeError
  :refused
end
check "nested unknown", misspelt, :refused

lamp = Lamp.create!(name: "a")
lamp.fill
lamp.save!
found = Lamp.find(lamp.id)
check "filled", [found.prefs, found.notes, found.tags], [{ "k" => "v" }, { "k" => "v" }, [1]]

check "filled by another", Lamp.filled(Lamp.create!(name: "b")), { "k" => "new" }
check "filled over a value", Lamp.filled(Lamp.create!(name: "b", prefs: { "k" => 1 })), { "k" => 1 }

Lamp.create!(name: "first")
check "a record read twice", Lamp.first_filled, { "k" => "v" }
check "a subclass's record", Lamp.filled_desk, { "k" => "v" }
Lamp.create!(name: "own")
check "a local of the same name", Lamp.beside_own_local, "mine"
check "a writer that keeps it as nil", Lamp.new.fill_extra, "Hash"
abstract = Lamp.new(name: "z")
abstract.remember("k", "v")
abstract.save!
check "in an abstract class", Lamp.find(abstract.id).prefs, { "k" => "v" }
check "no model", Shade.new.fill, "Hash"
check "no model's own reader", Shade.new.note, { "k" => "v" }
check "a class's attribute", Shade.tag, [1]
check "an empty value stored as NULL", Lamp.new.mark, "Hash"
room.hang(%w[p q])
check "built", Lamp.where(name: %w[p q]).order(:name).map(&:prefs), [{ "k" => "p" }, { "k" => "q" }]
"##;

/// A subclass's writer, which Spinel leaves an unknown attribute, String keys, which its `update!` does not take, and what only this runtime's lookup and casts could mistake.
const SUBCLASS: &str = r##"desk = DeskLamp.create!(name: "d")
desk.update_attribute(:arm, "long")
desk.assign_attributes(arm: "longer", color: "red")
desk.save!
got = [Lamp.find(desk.id).nick, Lamp.find(desk.id).prefs]
raise "subclass: #{got.inspect}" unless got == ["LONGER", { "color" => "red" }]
desk.memo = "m"
given = { "memo" => nil, "color" => nil }
desk.update!(given)
raise "nil: #{desk.memo.inspect}" unless desk.memo.nil? && Lamp.find(desk.id).prefs == { "color" => nil }
desk.update_attribute(:price, 1r / 4)
raise "price: #{Lamp.find(desk.id).price}" unless Lamp.find(desk.id).price == 0.25
desk.assign_attributes(sized: { "w" => 1 }, name: "wide")
raise "a Hash last: #{desk.sized}" unless desk.sized == "wide 1"
[nil, []].each do |given|
  desk.update(given)
  raise "updated with #{given.inspect}"
rescue ArgumentError
  nil
end
desk.update!(name_raw: "text")
raise "name_raw: #{desk.name_raw}" unless desk.name_raw == "text"
begin
  desk.assign_attributes("seen_at_raw" => "2024-01-01")
  raise "assigned"
rescue ActiveModel::UnknownAttributeError
  nil
end
"##;

const DESK_LAMP: &str = "class DeskLamp < Lamp\n  attr_accessor :name_raw\n  attr_reader :sized\n\n  def sized=(value)\n    @sized = \"#{name} #{value[\"w\"]}\"\n  end\n\n  def arm=(value)\n    self.nick = value\n  end\nend\n";

fn app() -> Overlay {
    empty_app()
        .write(
            "db/schema.rb",
            &format!("ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"lamps\", force: :cascade do |t|\n{COLUMNS}  end\n\n  create_table \"rooms\", force: :cascade do |t|\n    t.string \"title\"\n  end\nend\n"),
        )
        .write("app/models/application_record.rb", BASE)
        .write("app/models/blank_coder.rb", CODER)
        .write("app/models/shade.rb", SHADE)
        .write("app/models/lamp.rb", LAMP)
        .write("app/models/desk_lamp.rb", DESK_LAMP)
        .write("app/models/room.rb", ROOM)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

#[test]
fn an_attribute_write_goes_through_the_records_writer() {
    app().run_ruby(&format!("{WRITES}{SUBCLASS}")).assert_passes();
}

/// `room.update(room_params)` where the parameters come to a model as the object that stands for them.
#[test]
fn permitted_parameters_update_a_model_with_its_own_writer() {
    app()
        .write("app/models/changer.rb", "class Changer\n  def self.change(record, given)\n    record.update(given)\n    record\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :rooms, only: :update\nend\n")
        .write(
            "app/controllers/rooms_controller.rb",
            "class RoomsController < ApplicationController\n  def update\n    Changer.change(Room.find(params[:id]), room_params)\n    head :ok\n  end\n\n  private\n\n  def room_params\n    params.require(:room).permit(:title)\n  end\nend\n",
        )
        .run_ruby(
            r##"room = Changer.change(Room.create!(title: "a"), RoomParams.from_raw({ "room" => { "title" => "b" } }))
raise room.title unless Room.find(room.id).title == "b"
"##,
        )
        .assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_attribute_write_goes_through_the_records_writer_on_spinel() {
    app().run_spinel_with_db(WRITES).assert_passes();
}

#[test]
fn an_attribute_write_answers_the_same_on_rails() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r#"require {helper:?}
unless RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  warn "skipping the attribute write oracle: #{{RailsOracle.label}} needs activerecord and sqlite3"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define do
  create_table(:lamps) do |t|
{COLUMNS}  end
  create_table(:rooms) {{ |t| t.string :title }}
end
{BASE}{CODER}{SHADE}{LAMP}{DESK_LAMP}{ROOM}{WRITES}{SUBCLASS}"#
    );
    let Some(out) = prerequisite::output_of(std::process::Command::new("ruby").args(["-e", &script])) else {
        return;
    };
    if out.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&out.stderr).trim());
        return;
    }
    assert!(out.status.success(), "stderr:\n{}", String::from_utf8_lossy(&out.stderr));
}
