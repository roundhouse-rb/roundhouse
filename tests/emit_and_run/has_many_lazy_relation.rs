//! A `has_many` read answers its rows and, for `where`, scopes, `build` and the like, a Relation over
//! them. A page mostly walks rows it preloaded: Campfire's room page reads the boosts of 40 messages
//! and asks no Relation of them, and building one per read was a third of the page's objects. So the
//! Relation is built by the first method that needs it, as Rails' `CollectionProxy#scope` is, and
//! answers as if it had been built at the read.

use super::emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "name"
  end

  create_table "cards", force: :cascade do |t|
    t.integer "board_id"
    t.string "title"
    t.integer "points", default: 0
    t.boolean "archived", default: false
  end

  create_table "docs", force: :cascade do |t|
    t.integer "board_id"
    t.string "type"
    t.string "title"
    t.string "tenant"
  end

  create_table "pins", force: :cascade do |t|
    t.integer "board_id"
    t.string "title"
  end

  create_table "notes", force: :cascade do |t|
    t.string "notable_type"
    t.integer "notable_id"
    t.string "body"
  end
end
"#;

const BOARD: &str = r#"class Board < ApplicationRecord
  has_many :cards
  has_many :docs
  has_many :pins
  has_many :notes, as: :notable

  def stage(title)
    cards.build(title: title)
  end

  def annotate(body)
    notes.build(body: body)
  end
end
"#;

const CARD: &str = r#"class Card < ApplicationRecord
  belongs_to :board
  scope :heavy, -> { where("points >= ?", 5) }

  def self.titles
    order(:id).map(&:title)
  end
end
"#;

const DOC: &str = "class Doc < ApplicationRecord\n  belongs_to :board\n  default_scope { where(tenant: Current.tenant) }\nend\n";

const MEMO: &str = "class Memo < Doc\nend\n";

const CURRENT: &str = "class Current < ActiveSupport::CurrentAttributes\n  attribute :tenant\nend\n";

const PIN: &str = "class Pin < ApplicationRecord\n  belongs_to :board\n  default_scope { where(board_id: 1) }\nend\n";

const NOTE: &str = "class Note < ApplicationRecord\n  belongs_to :notable, polymorphic: true\nend\n";

/// The batch loaders are emitted for an app that has an `includes` in its own source.
const CONTROLLER: &str = r#"class BoardsController < ApplicationController
  def index
    render json: Board.includes(:cards, :docs, :pins, :notes).map { |b| b.cards.map(&:title) + b.docs.map(&:title) + b.pins.map(&:title) + b.notes.map(&:body) }
  end
end
"#;

/// Two boards, `board` the first with its associations preloaded; `BUILT` counts the relations built;
/// `check` collects every wrong answer, so one run names them all.
const SETUP: &str = r##"
BUILT = [0]
ActiveRecord::Relation.prepend(Module.new do
  def initialize(*args)
    BUILT[0] += 1
    super
  end
end)
def built
  before = BUILT[0]
  yield
  BUILT[0] - before
end
def seed
  [Card, Doc, Note, Board].each { |model| model.unscoped.delete_all }
  first = Board.create!(name: "first")
  second = Board.create!(name: "second")
  [["one", 1, false], ["two", 8, false], ["three", 9, true]].each { |t, p, a| Card.create!(board_id: first.id, title: t, points: p, archived: a) }
  Card.create!(board_id: second.id, title: "other", points: 7)
  Current.tenant = "ours"
  Doc.create!(board_id: first.id, title: "ours", tenant: "ours")
  Doc.create!(board_id: first.id, title: "theirs", tenant: "theirs")
  Note.create!(notable_type: "Board", notable_id: first.id, body: "mine")
  Note.create!(notable_type: "Card", notable_id: first.id, body: "a card's")
end
def board
  seed
  Board.includes(:cards, :docs, :notes).order(:id).to_a.first
end
WRONG = []
def check(what, got, want)
  WRONG << "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
"##;

fn run(script: &str) {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :boards, only: %i[index]\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/board.rb", BOARD)
        .write("app/models/card.rb", CARD)
        .write("app/models/current.rb", CURRENT)
        .write("app/models/doc.rb", DOC)
        .write("app/models/memo.rb", MEMO)
        .write("app/models/pin.rb", PIN)
        .write("app/models/note.rb", NOTE)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/boards_controller.rb", CONTROLLER)
        .run_ruby(&format!("{SETUP}\n{script}\nraise WRONG.join(\"\\n\") unless WRONG.empty?\n"))
        .assert_passes();
}

/// Walking a preloaded has_many costs the proxy and what it keeps, whatever the Relation would hold.
#[test]
fn a_page_that_walks_preloaded_rows_builds_no_relation() {
    run(r##"
seed
198.times { |i| Card.create!(board_id: Board.create!(name: "b#{i}").id, title: "c#{i}") }
walk = ->(boards) { boards.each { |b| b.cards.each { |c| c } } }
walk.(Board.includes(:cards).to_a)
boards = Board.includes(:cards).to_a
GC.disable
before = GC.stat(:total_allocated_objects)
relations = built { walk.(boards) }
objects = (GC.stat(:total_allocated_objects) - before).fdiv(boards.size).round(1)
GC.enable
check("relations built by walking #{boards.size} preloaded has_many", relations, 0)
# The proxy, its instance variables and what builds its Relation.
WRONG << "a preloaded has_many read allocates #{objects} objects, want at most 3.5" if objects > 3.5

{
  "each" => ->(cards) { cards.each { |c| c } },
  "map" => ->(cards) { check("map", cards.map(&:title), %w[one two three]) },
  "size" => ->(cards) { check("size", [cards.size, cards.length, cards.empty?, cards.any?], [3, 3, false, true]) },
  "first and last" => ->(cards) { check("first and last", [cards.first.title, cards.last.title, cards[1].title], %w[one three two]) },
  "take" => ->(cards) { check("take", [cards.take.title, cards.take(2).size], ["one", 2]) },
  "to_a" => ->(cards) { check("to_a", cards.to_a.class, Array) },
  "is_a?(Array)" => ->(cards) { check("is_a?(Array)", [cards.is_a?(Array), Array === cards], [true, true]) },
  "select with a block" => ->(cards) { check("select with a block", cards.select { |c| c.points > 5 }.size, 2) },
  "find with a block" => ->(cards) { check("find with a block", cards.find { |c| c.points > 5 }.title, "two") },
  "count with a block" => ->(cards) { check("count with a block", cards.count { |c| c.points > 5 }, 2) },
  "sum with a block" => ->(cards) { check("sum with a block", cards.sum { |c| c.points }, 18) },
  "as_json" => ->(cards) { check("as_json", cards.as_json.map { |c| c["title"] }, %w[one two three]) },
}.each do |what, use|
  cards = nil
  owner = board
  check("relations built by #{what}", built { cards = owner.cards; use.(cards) }, 0)
  check("#{what}: the preloaded read is one object", owner.cards.equal?(cards), true)
end

queries = []
Db.singleton_class.prepend(Module.new { define_method(:prepare) { |sql, *rest| queries << sql; super(sql, *rest) } })
cards = board.cards
queries.clear
check("the preloaded rows in another order", cards.order(points: :desc).map(&:title), %w[three two one])
check("the queries ordering preloaded rows runs", queries, [])
"##);
}

/// Every method that needs the Relation gets it, with the owner's key, and the next one gets the same.
#[test]
fn each_method_that_needs_the_relation_builds_it() {
    run(r##"
titles = ->(cards) { cards.map(&:title) }
[
  ["where", ->(c) { titles.(c.where(archived: true)) }, %w[three]],
  ["where with a String", ->(c) { titles.(c.where("points > ?", 5)) }, %w[two three]],
  ["where.not", ->(c) { titles.(c.where.not(archived: true)) }, %w[one two]],
  ["find_by", ->(c) { [c.find_by(title: "two").title, c.find_by(title: "other")] }, ["two", nil]],
  ["find with an id", ->(c) { c.find(Card.find_by(title: "two").id).title }, "two"],
  ["find with ids", ->(c) { c.find(*Card.where(title: %w[one two]).order(:id).map(&:id)).size }, 2],
  ["find with another owner's id", ->(c) { begin; c.find(Card.find_by(title: "other").id); rescue ActiveRecord::RecordNotFound; :not_found; end }, :not_found],
  ["count", ->(c) { c.count }, 3],
  ["count with a column", ->(c) { c.count(:title) }, 3],
  ["sum with a column", ->(c) { c.sum(:points) }, 18],
  ["select with a column", ->(c) { titles.(c.select(:title).order(:id)) }, %w[one two three]],
  ["a scope", ->(c) { titles.(c.heavy) }, %w[two three]],
  ["a class method", ->(c) { c.titles }, %w[one two three]],
  ["pluck", ->(c) { c.pluck(:title) }, %w[one two three]],
  ["order", ->(c) { titles.(c.order(points: :desc)) }, %w[three two one]],
  ["limit", ->(c) { c.limit(1).to_a.size }, 1],
  ["exists?", ->(c) { [c.exists?(title: "two"), c.exists?(title: "other")] }, [true, false]],
  ["maximum", ->(c) { c.maximum(:points) }, 9],
  ["update_all", ->(c) { c.update_all(points: 4); Card.where(points: 4).count }, 3],
  ["respond_to? of a scope", ->(c) { [c.respond_to?(:heavy), c.respond_to?(:titles), c.respond_to?(:unheard_of)] }, [true, true, false]],
  ["build", ->(c) { b = c.build(title: "new"); [b.board_id == Board.first.id, b.new_record?, c.size] }, [true, true, 4]],
  ["build with a block", ->(c) { c.build { |b| b.title = "block" }.title }, "block"],
  ["new", ->(c) { c.new(title: "new").board_id == Board.first.id }, true],
  ["create", ->(c) { [c.create(title: "new").persisted?, c.size, Card.count] }, [true, 4, 5]],
  ["create!", ->(c) { [c.create!(title: "new").board_id == Board.first.id, c.size, Card.count] }, [true, 4, 5]],
  ["<<", ->(c) { [(c << Card.new(title: "pushed")).equal?(c), c.size, Card.last.board_id == Board.first.id] }, [true, 4, true]],
  ["delete_all", ->(c) { c.delete_all; [c.size, Card.where(board_id: Board.first.id).count, Card.where(title: "other").count] }, [0, 0, 1]],
  ["destroy_all", ->(c) { c.destroy_all; [c.size, titles.(Card.all)] }, [0, %w[other]]],
  ["find_or_create_by", ->(c) { [c.find_or_create_by(title: "one").points, c.find_or_create_by(title: "new").board_id == Board.first.id] }, [1, true]],
  ["find_or_create_by!", ->(c) { [c.find_or_create_by!(title: "one").points, c.find_or_create_by!(title: "new").board_id == Board.first.id] }, [1, true]],
  ["create_or_find_by", ->(c) { c.create_or_find_by(title: "new").board_id == Board.first.id }, true],
  ["create_or_find_by!", ->(c) { c.create_or_find_by!(title: "new").board_id == Board.first.id }, true],
  ["reload", ->(c) { Card.create!(board_id: Board.first.id, title: "later"); [c.size, c.reload.size] }, [3, 4]],
].each do |what, use, want|
  cards = board.cards
  got = begin
    use.(cards)
  rescue StandardError => e
    e.class
  end
  check(what, got, want)
  relation = cards._relation
  check("#{what}: the Relation is kept", [relation.is_a?(ActiveRecord::Relation), cards._relation.equal?(relation)], [true, true])
end
owner = board
owner.cards.build(title: "saved with its owner")
owner.save!
check("a record built through the read is its owner's to save", Card.where(title: "saved with its owner").count, 1)
owner = board
check("a polymorphic has_many", [owner.notes.where("1 = 1").map(&:body), owner.notes.build(body: "x").notable_type, Board.new.notes.build(body: "x").notable_type], [%w[mine], "Board", "Board"])
pinned = Board.create!(name: "pinned")
Pin.unscoped.create!(board_id: pinned.id, title: "pin")
pinned = Board.includes(:pins).find_by!(name: "pinned")
check("a default scope on the foreign key itself", pinned.pins.where("1 = 1").map(&:title), %w[pin])
Card.where(title: "other").update_all(board_id: 0)
check("an unsaved owner", [Board.new.cards.count, Board.new.cards.heavy.to_a, Board.new.stage("held").title], [0, [], "held"])
"##);
}

/// The Relation built late is the one the read would have built. Every answer here is Rails 8.1.4's.
#[test]
fn a_relation_built_after_the_read_is_the_reads() {
    run(r##"
all = %w[one two three]
cards = board.cards
check("a scoping opened after the read", Card.where(archived: true).scoping { [cards.where("points > 0").map(&:title), cards.find_by(title: "one")&.title] }, [all, "one"])
check("and once it has closed", cards.where("points > 0").map(&:title), all)
docs = board.docs
check("a scoping opened after the read keeps the default scope", Doc.where(title: "theirs").scoping { docs.where("1 = 1").map(&:title) }, %w[ours])
owner = board
check("a build in a scoping the read is in", Card.where(archived: true).scoping { owner.cards.build(title: "x").archived }, true)
owner = Board.find_by!(name: "first")
check("a read in its association's own scoping", owner.cards.where(archived: true).scoping { owner.cards.where("points > 0").map(&:title) }, %w[three])
owner = board
owner.docs.size
Doc.unscoped { owner.docs.where("1 = 1").to_a }
check("a read after a first use inside unscoped", owner.docs.where("1 = 1").map(&:title), %w[ours])
owner = board
owner.docs.size
Current.tenant = "theirs"
owner.docs.where("1 = 1").to_a
Current.tenant = "ours"
check("a read after a first use under another tenant", owner.docs.where("1 = 1").map(&:title), %w[ours])
owner = board
check("a read inside unscoped", Doc.unscoped { owner.docs.where("1 = 1").map(&:title) }, %w[ours theirs])
owner = board
docs = Memo.unscoped { owner.docs }
check("a read inside a subclass's unscoped, first used in the model's", Doc.unscoped { docs.where("1 = 1").map(&:title) }, %w[ours theirs])
owner = board
check("a polymorphic read inside a scoping", Note.where("1 = 1").scoping { owner.notes.where("1 = 1").map(&:body) }, %w[mine])
cards = board.cards
copy = cards.dup
copy.create!(title: "through the copy")
check("a record created through a copy", cards.order(:id).map(&:title), all + ["through the copy"])
# Another thread's first use, between this one's look at what the proxy holds and its use of it.
cards = board.cards
source = cards.instance_variable_get(:@_relation_source)
if source.is_a?(Array)
  looked = false
  source.define_singleton_method(:is_a?) do |type|
    unless looked
      looked = true
      cards._relation
    end
    super(type)
  end
end
check("two first uses at once", cards.where(archived: true).map(&:title), %w[three])
cards = board.cards
Card.create!(board_id: Board.first.id, title: "later")
check("a row saved after the read", [cards.size, cards.where(title: "later").count], [3, 1])
cards = board.cards.freeze
check("a frozen read", cards.respond_to?(:heavy), true)
Card.create!(board_id: Board.first.id, title: "after the freeze")
# Rails refuses to reset a frozen association; here it reads again, and the calls after it see that.
check("a reset of a frozen read", cards.tap(&:reset).order(:id).map(&:title).last, "after the freeze") if cards.is_a?(Array)
"##);
}
