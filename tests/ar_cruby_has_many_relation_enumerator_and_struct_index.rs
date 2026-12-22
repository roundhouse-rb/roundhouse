//! CRuby ActiveRecord::Relation has_many readers, blockless Enumerators,
//! collection proxy delegation, and Struct#[]/[]= parity.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

#[test]
fn cruby_has_many_relation_enumerator_and_struct_index_parity() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :boards do |t|
    t.string :name
  end
  create_table :members do |t|
    t.integer :board_id
    t.string :role
  end
  create_table :cards do |t|
    t.integer :board_id
    t.string :title
    t.integer :points
    t.boolean :archived, default: false
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/board.rb",
            r#"class Board < ApplicationRecord
  has_many :members
  alias roster members
  has_many :cards

  def self.active_card_count_for(template)
    template.cards.active.count
  end

  def ensure_member!(role)
    rel = members
    found = rel.find_by(role: role)
    return found if found
    rel.find_or_create_by(role: role)
  end

  def card_titles_sql
    cards.select(:title).order(:id).map(&:title)
  end

  def stage_card(title)
    cards.build(title: title)
  end

  def build_on_rel(rel, attrs)
    rel.build(attrs)
  end
end
"#,
        )
        .write(
            "app/models/member.rb",
            "class Member < ApplicationRecord\n  belongs_to :board\nend\n",
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  belongs_to :board
  scope :active, -> { where(archived: false) }
  scope :heavy, -> { where("points >= ?", 5) }

  def self.total_points
    sum(:points).to_i
  end
end
"#,
        )
        .write(
            "app/models/catalog.rb",
            r#"class Catalog
  Entry = Struct.new(:key, :limit, :meta, keyword_init: true) do
    def effective_limit
      self[:limit] || 10
    end
  end

  class Pair < Struct.new(:left, :right)
  end

  ValuesStruct = Struct.new(:values, :other)

  CustomIndex = Struct.new(:x) do
    def [](_k)
      99
    end

    def to_h
      { x: 99 }
    end
  end

  Cyclic = Struct.new(:x)
end
"#,
        )
        .write(
            "test/models/relation_and_struct_test.rb",
            r##"require "test_helper"

class RelationAndStructTest < ActiveSupport::TestCase
  test "has_many returns Relation supporting local find_by, find_or_create_by!, scopes, select, and Enumerator" do
    board = Board.create!(name: "Main")
    other = Board.create!(name: "Other")

    # Local variable `rel = members` keeps Relation semantics and seeds board_id.
    m1 = board.ensure_member!("admin")
    assert_equal board.id, m1.board_id
    assert_equal "admin", m1.role
    m1_again = board.ensure_member!("admin")
    assert_equal m1.id, m1_again.id
    rel = board.members
    m2 = rel.find_or_create_by!(role: "ops")
    assert_equal board.id, m2.board_id
    assert_equal "ops", m2.role
    assert_equal 0, other.members.count

    # build / create! with block & <<
    built = board.cards.build { |c| c.title = "Draft"; c.points = 2; c.archived = false }
    assert_equal board.id, built.board_id
    assert built.new_record?

    c1 = board.cards.create!(title: "Alpha", points: 3, archived: false)
    c2 = board.cards.create!(title: "Beta", points: 8, archived: false)
    c3 = board.cards.create!(title: "Old", points: 5, archived: true)
    c4 = Card.new(title: "Gamma", points: 1, archived: false)
    board.cards << c4
    assert_equal board.id, c4.reload.board_id

    # Untyped receiver scope chain (`template.cards.active.count`) + model class method via scoping
    assert_equal 3, Board.active_card_count_for(board)
    assert_equal 1, board.cards.active.heavy.count
    assert_equal 12, board.cards.active.total_points

    # Unsaved owner returns empty Relation (supports scopes/count/empty?)
    unsaved = Board.new(name: "Unsaved")
    assert_equal 0, unsaved.cards.active.count
    assert unsaved.cards.empty?
    # Detached build on an unsaved held association registers and persists on save!
    unsaved_rel = unsaved.cards
    draft = unsaved.build_on_rel(unsaved_rel, title: "HeldDraft", points: 4, archived: false)
    assert draft.new_record?
    unsaved.save!
    assert_equal unsaved.id, draft.reload.board_id
    # Detached build on an unsaved unheld association raises instead of silently dropping.
    unheld = Board.new(name: "Unheld")
    assert_raises(NotImplementedError) { unheld.build_on_rel(unheld.members, role: "ghost") }
    # Association alias keeps Relation behavior.
    assert_equal 2, board.roster.where(role: [ "admin", "ops" ]).count

    # SQL select(:col) vs Enumerable select { ... } vs bare select ArgumentError
    assert_equal [ "Alpha", "Beta", "Old", "Gamma" ], board.card_titles_sql
    assert_equal [ "Beta" ], board.cards.select { |c| c.points >= 8 }.map(&:title)
    assert_raises(ArgumentError) { board.cards.select }

    # Blockless Enumerators: each.with_index, map.with_index, index_by.with_index
    indexed = board.cards.active.order(:id).each.with_index(1).map { |c, i| "#{i}:#{c.title}" }
    assert_equal [ "1:Alpha", "2:Beta", "3:Gamma" ], indexed
    mapped = board.cards.active.order(:id).map.with_index { |c, i| "#{i}=#{c.title}" }
    assert_equal [ "0=Alpha", "1=Beta", "2=Gamma" ], mapped
    by_title = board.cards.active.order(:id).index_by.each(&:title)
    assert_equal "Alpha", by_title["Alpha"].title

    # Indexing, block find, block sum, Array delegation, JSON
    ordered = board.cards.active.order(:id)
    assert_equal "Alpha", ordered[0].title
    assert_equal "Gamma", ordered[-1].title
    assert_equal "Beta", ordered.find { |c| c.points == 8 }.title
    assert_equal 12, ordered.sum { |c| c.points }
    assert_equal 3, ordered.uniq.length
    assert ordered.all?
    assert_equal "Alpha", ordered.as_json.first["title"]
    parsed = JSON.parse(ordered.to_json)
    assert_equal 3, parsed.length
    assert_equal "Alpha", parsed.first["title"]
  end

  test "Struct.new supports [], []=, members, values, to_h, dig, and ==" do
    e = Catalog::Entry.new(key: "base", limit: nil, meta: { disk: 50 })
    assert_equal 10, e.effective_limit
    e[:limit] = 25
    assert_equal 25, e.effective_limit
    assert_equal 25, e["limit"]
    assert_equal "base", e[0]
    assert_equal "base", e[0.0]
    assert_equal({ disk: 50 }, e[-1])
    e[-2] = 30
    assert_equal 30, e.limit
    e[1.0] = 35
    assert_equal 35, e.limit
    e[1] = 30
    assert_equal [ :key, :limit, :meta ], Catalog::Entry.members
    assert_equal [ :key, :limit, :meta ], e.members
    assert_equal [ "base", 30, { disk: 50 } ], e.values
    assert_equal({ key: "base", limit: 30, meta: { disk: 50 } }, e.to_h)
    assert_equal 50, e.dig(:meta, :disk)
    assert_nil e.dig(:missing)
    assert_equal Catalog::Entry.new(key: "base", limit: 30, meta: { disk: 50 }), e
    assert_raises(NameError) { e[:nope] }
    assert_raises(IndexError) { e[99] }

    p = Catalog::Pair.new("L", "R")
    assert_equal "L", p[:left]
    assert_equal "R", p[1]
    p["right"] = "R2"
    assert_equal "R2", p.right
    assert_equal Catalog::Pair.new("L", "R2"), p

    # Member named :values must not break to_a, deconstruct, or ==
    v1 = Catalog::ValuesStruct.new(1, 2)
    v2 = Catalog::ValuesStruct.new(1, 3)
    assert_equal [ 1, 2 ], v1.to_a
    assert_equal [ 1, 2 ], v1.deconstruct
    refute_equal v1, v2

    # Overridden []/to_h must not corrupt dig/deconstruct_keys; oversized/out-of-range keys return {}
    ci = Catalog::CustomIndex.new(2)
    assert_equal 2, ci.dig(:x)
    assert_equal({ x: 2 }, ci.deconstruct_keys([ :x ]))
    assert_equal({ x: 2 }, ci.deconstruct_keys(nil))
    assert_equal({}, ci.deconstruct_keys([ :x, :x ]))
    assert_equal({}, ci.deconstruct_keys([ 1 ]))
    assert_equal({}, ci.deconstruct_keys([ -2 ]))

    # Cyclic struct equality terminates cleanly
    c1 = Catalog::Cyclic.new(nil)
    c2 = Catalog::Cyclic.new(nil)
    c1.x = c1
    c2.x = c2
    assert_equal c1, c2
  end
end
"##,
        )
        .run_test("test/models/relation_and_struct_test.rb");

    run.assert_passes();
}

#[test]
fn spinel_keeps_has_many_fold_and_omits_cruby_struct_index() {
    let (emitted, _errors) = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :boards do |t|
    t.string :name
  end
  create_table :cards do |t|
    t.integer :board_id
    t.string :title
  end
end
"#,
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/board.rb", "class Board < ApplicationRecord\n  has_many :cards\nend\n")
        .write("app/models/card.rb", "class Card < ApplicationRecord\n  belongs_to :board\nend\n")
        .write("app/models/catalog.rb", "class Catalog\n  Entry = Struct.new(:key, :limit, keyword_init: true)\nend\n")
        .emit(BuildTarget::Spinel);

    let catalog = std::fs::read_to_string(emitted.as_path().join("app/models/catalog.rb")).expect("read catalog.rb");
    assert!(
        !catalog.contains("def [](key)"),
        "Spinel AOT must not emit CRuby Struct#[]:\n{catalog}"
    );
    let board = std::fs::read_to_string(emitted.as_path().join("app/models/board.rb")).expect("read board.rb");
    assert!(
        board.contains("Db.prepare"),
        "Spinel AOT should keep folded has_many Arel query:\n{board}"
    );
}
