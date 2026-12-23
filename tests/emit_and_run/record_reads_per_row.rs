//! What a page asks again and again while it reads and shows its rows costs no object it throws away.
//! Campfire's room page shows 40 messages, and asked for each of these at least 40 times.
//!
//! Each test counts the objects of one such question, then holds the answers to what they were.

use super::emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "rooms", force: :cascade do |t|
    t.string "name"
    t.string "type"
  end

  create_table "messages", force: :cascade do |t|
    t.integer "room_id"
    t.string "title"
    t.integer "points", default: 0
    t.integer "state", default: 0, null: false
    t.datetime "sent_at"
  end

  create_table "pins", force: :cascade do |t|
    t.integer "room_id"
    t.string "title"
    t.boolean "hidden", default: false
  end
end
"#;

const ROOM: &str = r#"class Room < ApplicationRecord
  has_many :messages
  has_many :posts, class_name: "Message"
  has_many :pins

  def late = messages.where("points >= 0").order(:id)
end
"#;

const OPEN: &str = r#"class Rooms::Open < Room
  def [](name)
    case name.to_s
    when "asked" then name
    else super
    end
  end
end
"#;

/// Whatever it does not know its parent answers, and is asked by the name as it was given.
const HALL: &str = r#"class Rooms::Hall < Rooms::Open
  def [](name)
    case name.to_s
    when "door" then "shut"
    else super
    end
  end
end
"#;

const MESSAGE: &str = r#"class Message < ApplicationRecord
  belongs_to :room
  enum :state, { fresh: 0, seen: 1 }, default: :fresh
  attribute :draft, :boolean, default: false
  alias_attribute :headline, :title
end
"#;

/// A model may have a `Symbol` of its own.
const PIN: &str = r#"class Pin < ApplicationRecord
  Symbol = "pushpin"
  belongs_to :room
  default_scope { where(hidden: false) }
end
"#;

/// The batch loaders are emitted for an app that has an `includes` in its own source.
const CONTROLLER: &str = r#"class RoomsController < ApplicationController
  def index
    render json: Room.includes(:messages, :posts, :pins).map { |r| (r.messages + r.posts + r.pins).map(&:title) }
  end
end
"#;

/// `objects` is what one call of the block allocates, less the loop's own; `check` collects every wrong
/// answer, so one run names them all.
const SETUP: &str = r##"
WRONG = []
def check(what, got, want)
  WRONG << "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
def error_of
  yield
  nil
rescue StandardError => e
  e.class
end
def objects(times = 200)
  yield
  GC.disable
  empty = GC.stat(:total_allocated_objects)
  times.times { nil }
  empty = GC.stat(:total_allocated_objects) - empty
  before = GC.stat(:total_allocated_objects)
  times.times { yield }
  ((GC.stat(:total_allocated_objects) - before - empty) / times.to_f).round(1)
ensure
  GC.enable
end
ROOM = Room.create!(name: "lobby")
%w[one two three].each_with_index { |t, i| Message.create!(room_id: ROOM.id, title: t, points: i) }
Pin.create!(room_id: ROOM.id, title: "seen")
Pin.create!(room_id: ROOM.id, title: "unseen", hidden: true)
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :rooms, only: %i[index]\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/room.rb", ROOM)
        .write("app/models/rooms/open.rb", OPEN)
        .write("app/models/rooms/hall.rb", HALL)
        .write("app/models/message.rb", MESSAGE)
        .write("app/models/pin.rb", PIN)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/rooms_controller.rb", CONTROLLER)
}

fn run(script: &str) {
    run_in(app(), script);
}

fn run_in(app: emit_and_run::Overlay, script: &str) {
    app.run_ruby(&format!("{SETUP}\n{script}\nraise WRONG.join(\"\\n\") unless WRONG.empty?\n")).assert_passes();
}

/// Every has_many read asks its model for a default scope.
#[test]
fn a_model_with_no_default_scope_answers_one_empty_hash() {
    run(r##"
check("objects to ask Message for its default scope", objects { Message._default_scope_where }, 0.0)
check("Message's default scope", Message._default_scope_where, {})
check("writing in the empty scope", error_of { Message._default_scope_where[:title] = "x" }, FrozenError)
check("Pin's default scope", Pin._default_scope_where, { hidden: false })
check("rows", [Message.count, Pin.count, Pin.unscoped.count], [3, 1, 2])
check("a record built through each", [Message.new.points, Pin.new.hidden], [0, false])
check("a condition on a model with no scope", Message.where(title: "two").map(&:title), ["two"])
check("and the model after it", Message.order(:id).map(&:title), %w[one two three])
"##);
}

/// A chain on a has_many asks each row it loads whether its key was selected, before it seats the owner on it.
#[test]
fn asking_a_row_for_a_column_builds_no_list_of_columns() {
    run(r##"
row = Message.order(:id).first
pin = Pin.order(:id).first
check("objects to ask a row for a column", [objects { row.has_attribute?(:room_id) }, objects { pin.has_attribute?(:room_id) }], [0.0, 0.0])
check("a column, an attribute, an association, a stranger",
      [row.has_attribute?(:title), row.has_attribute?(:draft), row.has_attribute?(:room), row.has_attribute?(:nope)],
      [true, true, false, false])
some = Message.select(:id, :title).order(:id).first
check("a row of two columns", [some.has_attribute?(:title), some.has_attribute?(:room_id), some.has_attribute?(:id)], [true, false, true])
check("each class its own columns",
      [Message.column_names, Pin.column_names, Room.column_names, Rooms::Open.column_names],
      [%w[id room_id title points state sent_at], %w[id room_id title hidden], %w[id name type], %w[id name type]])
check("each class's lists", [Message, Pin, Room, Rooms::Open].map { |m| [m.schema_columns, m.schema_attribute_api_names] }, [[%i[id room_id title points state sent_at], [:draft]], [%i[id room_id title hidden], []], [%i[id name type], []], [%i[id name type], []]])
check("writing in the lists", [error_of { Message.schema_columns << :mine }, error_of { Pin.schema_attribute_api_names << :mine }], [FrozenError, FrozenError])
check("the owner each row holds", [ROOM.reload.messages.to_a, ROOM.late.to_a].map { |rows| rows.map { |m| m.room.equal?(ROOM) } }, [[true] * 3, [true] * 3])
"##);
}

/// A `belongs_to` preload reads each row's key as `row[:room_id]`.
#[test]
fn reading_a_column_by_its_symbol_copies_no_name() {
    run(r##"
row = Message.order(:id).first
check("objects to read a column by its Symbol", objects { row[:room_id] }, 0.0)
row.update!(sent_at: Time.utc(2026, 1, 2, 3, 4, 5))
check("by Symbol", [row[:id], row[:title], row[:points], row[:room_id]], [row.id, "one", 0, ROOM.id])
check("by String", [row["id"], row["title"], row["points"], row["room_id"]], [row.id, "one", 0, ROOM.id])
check("an attribute and an alias", [row[:draft], row["draft"], row[:headline], row["headline"]], [false, false, "one", "one"])
check("a date and time", row[:sent_at].to_s[0, 10], "2026-01-02")
check("the date and time by String", row["sent_at"], row[:sent_at])
open = Rooms::Open.create!(name: "hall")
check("a model with its own reader", [open[:name], open["name"], open[:asked], open["asked"]], ["hall", "hall", :asked, "asked"])
hall = Rooms::Hall.create!(name: "north")
check("and one below it", [hall[:name], hall[:door], hall["door"], hall[:asked], hall["asked"]], ["north", "shut", "shut", :asked, "asked"])
pin = Pin.first
check("a model with a Symbol of its own", [pin[:title], pin["title"], Pin::Symbol], ["seen", "seen", "pushpin"])
check("the owner a preload finds", Message.includes(:room).order(:id).map { |m| m.room.name }, %w[lobby lobby lobby])
some = Message.select(:id, :title).order(:id).first
check("a column the select left out", [error_of { some[:points] }, error_of { some["points"] }],
      [ActiveModel::MissingAttributeError, ActiveModel::MissingAttributeError])
"##);
}

/// A has_many reader stores its proxy in the owner's `@messages_cache`, a name it spelled out at every first read.
#[test]
fn reading_a_preloaded_has_many_spells_its_cache_once() {
    run(r##"
fresh = -> { Room.includes(:messages, :posts, :pins).to_a.first }
fresh.call.then { |room| [room.messages, room.posts] }
rooms = Array.new(200) { fresh.call }
GC.disable
before = GC.stat(:total_allocated_objects)
rooms.each { |room| room.messages; room.posts }
per = ((GC.stat(:total_allocated_objects) - before) / 400.0).round(1)
GC.enable
# The proxy, its instance variables and what builds its Relation.
WRONG << "a preloaded has_many read allocates #{per} objects, want at most 3.5" if per > 3.5
room = fresh.call
check("three associations", [room.messages, room.posts, room.pins].map { |rows| rows.map(&:title) }, [%w[one two three], %w[one two three], ["seen"]])
check("the same object at the next read", [room.messages.equal?(room.messages), room.posts.equal?(room.posts), room.pins.equal?(room.pins)], [true, true, true])
"##);
}

/// Rails answers one pool per database; Campfire asks for it once per message, through its fragment cache.
#[test]
fn the_connection_pool_is_one_object() {
    run(r##"
base = ActiveRecord::Base
check("objects to ask for the pool", objects { base.connection_pool }, 0.0)
check("the same pool, from a model too", [base, Room].map { |c| c.connection_pool.equal?(base.connection_pool) }, [true, true])
check("its connection", base.connection_pool.with_connection { |c| c.select_value("SELECT COUNT(*) FROM messages").to_i }, 3)
check("a transaction seen through it",
      [base.connection_pool.with_connection(&:transaction_open?),
       base.transaction { base.connection_pool.with_connection(&:transaction_open?) }], [false, true])
"##);
}

/// A row's fragment is filed under `[:views, version, key]`, and each Symbol of it was copied before it was appended.
#[test]
fn a_cache_key_takes_a_symbol_by_its_name() {
    run(r##"
cache = ActiveSupport::Cache
words, names = ["views", ["rooms", "row"]], [:views, [:rooms, :row]]
check("objects a key of Symbols costs beside one of Strings",
      objects { cache.append_cache_key(+"", names) }, objects { cache.append_cache_key(+"", words) })
check("a key", cache.expand_cache_key([:views, ["v1", :rooms, 7, nil, true, [:row, "x"]]]), "views/v1/rooms/7//true/row/x")
check("a key with a record", cache.expand_cache_key([:views, ROOM]), "views/rooms/#{ROOM.id}")
check("a Symbol alone", cache.expand_cache_key(:views), "views")
check("a Symbol first, then written on", cache.expand_cache_key([:views]) << "!", "views!")
check("the Symbol after it", :views.name, "views")
"##);
}

/// A record's `has_many_attached` starts with a list of rows the batch loader replaces.
#[test]
fn a_new_attachments_proxy_builds_no_list() {
    run(r##"
many = ActiveStorage::AttachedMany
type, name = "Message", "files"
check("objects to make a proxy", objects { many.new(type, 1, name) }, 1.0)
unsaved = many.new("Message", nil, "files")
check("an unsaved record's", [unsaved.attachments, unsaved.attached?, unsaved.loaded?], [[], false, false])
unsaved.attachments << :mine
check("and after the app wrote in it", [unsaved.attachments, many.new("Message", nil, "files").attachments], [[], []])
loaded = many.new("Message", 1, "files")
rows = [:a, :b]
loaded._preload_rows(rows)
check("a preloaded proxy", [loaded.attachments.equal?(rows), loaded.loaded?, loaded.map(&:to_s), many.new("Message", nil, "files").to_a], [true, true, %w[a b], []])
"##);
}

/// Dirty compares a loaded row with what it was loaded with: `attributes`, a new Hash at each call.
#[test]
fn a_loaded_row_keeps_the_hash_it_built_as_its_baseline() {
    run(r##"
100.times { |i| Message.create!(room_id: ROOM.id, title: "m#{i}", points: i) }
hashes = lambda do |limit|
  Message.order(:id).limit(limit).to_a
  GC.start
  GC.disable
  before = ObjectSpace.count_objects[:T_HASH]
  Message.order(:id).limit(limit).to_a
  ObjectSpace.count_objects[:T_HASH] - before
ensure
  GC.enable
end
check("Hashes per loaded row", (hashes.(101) - hashes.(1)) / 100.0, 1.0)
row = Message.order(:id).first
row.attributes["title"] = "mine"
check("after the app wrote in what `attributes` answered", [row.changed?, row.title, row.attributes["title"]], [false, "one", "one"])
row.title = "uno"
check("a change", [row.changed?, row.changes], [true, { "title" => %w[one uno] }])
row.save!
check("the change saved", [row.changed?, row.saved_changes, row.attribute_previously_was("title"), Message.find(row.id).title], [false, { "title" => %w[one uno] }, "one", "uno"])
row.title = "due"
check("a change taken back by reload", [row.reload.title, row.changed?], ["uno", false])
found = Room.find(Rooms::Open.create!(name: "north").id)
found.name = "south"
check("a subclass's row, loaded by its parent", [found.class, found.changes, found.save, Room.find(found.id).name], [Rooms::Open, { "name" => %w[north south] }, true, "south"])
"##);
}

const TRACED: &str = r#"module Traced
  extend ActiveSupport::Concern

  def attributes
    (@seen ||= {}).merge!(super)
  end
end
"#;

/// A subclass's row is loaded by its parent's factory. This one's `attributes` answers a Hash it keeps, and changes at
/// the next call: with that Hash as the baseline no change would be seen, and `save` would write nothing.
const KEPT: &str = r##"
kept = Rooms::Annex.create!(name: "east", type: "Rooms::Annex")
found = Room.find(kept.id)
check("the Hash a subclass answers", found.attributes.equal?(found.attributes), true)
found.name = "west"
check("a change there", [found.class, found.changed?, found.save, Room.find(kept.id).name], [Rooms::Annex, true, true, "west"])
"##;

fn annex(body: &str) -> emit_and_run::Overlay {
    app().write("app/models/rooms/annex.rb", &format!("class Rooms::Annex < Rooms::Open\n{body}end\n"))
}

#[test]
fn a_subclass_that_answers_attributes_leaves_each_row_its_copy() {
    run_in(annex("  def attributes\n    (@seen ||= {}).merge!(super)\n  end\n"), KEPT);
    run_in(annex("  define_method(:attributes) { (@seen ||= {}).merge!(super()) }\n"), KEPT);
}

/// The same from a module, which a subclass includes and a model puts before itself.
#[test]
fn a_module_that_answers_attributes_leaves_each_row_its_copy() {
    let app = annex("  include Traced\n")
        .write("app/models/concerns/traced.rb", TRACED)
        .edit("app/models/message.rb", "  belongs_to :room\n", "  prepend Traced\n\n  belongs_to :room\n");
    let before_itself = r##"
row = Message.order(:id).first
check("the Hash a model answers", row.attributes.equal?(row.attributes), true)
row.title = "uno"
check("a change there too", [row.changed?, row.save, Message.find(row.id).title], [true, true, "uno"])
"##;
    run_in(app, &format!("{KEPT}{before_itself}"));
}

/// A snapshot the app's base class answers is every model's, though each has an `attributes` of its own.
#[test]
fn a_parent_that_answers_the_snapshot_leaves_each_row_its_copy() {
    let app = app().edit(
        "app/models/application_record.rb",
        "  primary_abstract_class\n",
        "  primary_abstract_class\n\n  def _attributes_snapshot = super.merge(\"seen\" => \"by the app\")\n",
    );
    run_in(app, r##"
row = Message.order(:id).first
check("the baseline", row.instance_variable_get(:@__last_saved_attributes)["seen"], "by the app")
"##);
}

/// A relation builds its lists before any scope is asked for, whatever the app names one.
#[test]
fn a_scope_named_as_the_list_setup_was_leaves_a_relation_whole() {
    let app = app().edit(
        "app/models/message.rb",
        "  belongs_to :room\n",
        "  belongs_to :room\n\n  scope :start_lists, -> { where(title: \"two\") }\n",
    );
    run_in(app, r##"
check("every row", Message.order(:id).map(&:title), %w[one two three])
check("the scope", Message.where(room_id: ROOM.id).start_lists.map(&:title), %w[two])
"##);
}

/// `allow_browser` and a page's platform checks ask for the browser's name many times a request.
#[test]
fn a_gecko_browsers_name_is_looked_for_once() {
    run(r##"
require File.expand_path("runtime/user_agent")
gecko = ->(products) { UserAgent.parse("Mozilla/5.0 (X11; Linux x86_64; rv:126.0) Gecko/20100101 #{products}".strip) }
firefox, unnamed = gecko.("Firefox/126.0"), gecko.("")
check("objects to ask for a browser", [objects { firefox.browser }, objects { unnamed.browser }], [0.0, 0.0])
check("each browser", ["Firefox/126.0", "Firefox/68.0 PaleMoon/28.1", "Camino/2.0", "Iceweasel/38.0", "Firefox/2.0 SeaMonkey/2.0", "Epiphany/3.0"].map { |p| gecko.(p).browser },
      ["Firefox", "PaleMoon", "Camino", "Iceweasel", "Firefox", "Mozilla"])
check("one of another family", UserAgent.parse("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36").browser, "Chrome")
"##);
}
