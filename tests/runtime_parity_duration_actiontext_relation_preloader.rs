//! Runtime parity for:
//! - `ActiveSupport::Duration#ago` / `#until` / `#before` / `#from_now` / `#since` / `#after` optional reference time
//! - `ActionText::Node#name=` write-through to bound `ActionText::Fragment`
//! - `Hash#except!`
//! - Grouped `Relation#count(column)` (`group_count_of` + CRuby `count_of` fallback)
//! - Appending `Relation#select` + `Relation#merge` preserving `select`
//! - `Relation#find` block form & multi-id form
//! - `ActiveRecord::Associations::Preloader` optional `scope:` Relation

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn runtime_parity_duration_actiontext_relation_preloader() {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "boards", force: :cascade do |t|
    t.string "name"
  end
  create_table "cards", force: :cascade do |t|
    t.integer "board_id"
    t.string "kind"
    t.string "label"
    t.boolean "archived", default: false
  end
end
"#,
        )
        .write(
            "app/models/board.rb",
            r#"class Board < ApplicationRecord
  has_many :cards
  has_many :active_cards, -> { where(archived: false).order(:id) }, class_name: "Card"
end
"#,
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  belongs_to :board
  scope :light, -> { select(:id, :board_id).select(:label) }
end
"#,
        )
        .write(
            "app/models/parity_probe.rb",
            r#"class ParityProbe
  def self.window_cutoff(now)
    [
      5.minutes.ago(now),
      5.minutes.before(now),
      5.minutes.until(now),
      5.minutes.from_now(now),
      5.minutes.since(now),
      5.minutes.after(now),
    ]
  end

  def self.rename_headings(html)
    frag = ActionText::Fragment.new(html)
    updated = frag.update do |doc|
      doc.css("h2").each { |h| h.name = "p" }
    end
    updated.to_s
  end

  def self.strip_keys(h)
    h.except!(:b, :c)
  end

  def self.distinct_labels_by_kind
    Card.group(:kind).distinct.count(:label)
  end

  def self.distinct_labels_by_kind_held
    rel = Card.group(:kind).distinct
    rel.count(:label)
  end

  def self.find_with_block(board, target)
    board.cards.find { |c| c.label == target }
  end

  def self.preload_active_light(boards)
    ActiveRecord::Associations::Preloader.new(
      records: boards,
      associations: [:active_cards],
      scope: Card.light
    ).call
    boards
  end

  def self.preload_filtered_cards(boards, kind)
    ActiveRecord::Associations::Preloader.new(
      records: boards,
      associations: :cards,
      scope: Card.where(kind: kind)
    ).call
    boards
  end

  def self.preload_filtered_board(cards, name)
    ActiveRecord::Associations::Preloader.new(
      records: cards,
      associations: :board,
      scope: Board.where(name: name)
    ).call
    cards
  end
end
"#,
        )
        .run_ruby(
            r#"
ref = Time.utc(2026, 6, 1, 12, 0, 0)
ago, before_t, until_t, from_now, since_t, after_t = ParityProbe.window_cutoff(ref)
raise "ago #{ago}" unless ago == ref - 300
raise "before #{before_t}" unless before_t == ref - 300
raise "until #{until_t}" unless until_t == ref - 300
raise "from_now #{from_now}" unless from_now == ref + 300
raise "since #{since_t}" unless since_t == ref + 300
raise "after #{after_t}" unless after_t == ref + 300

renamed = ParityProbe.rename_headings('<h2 class="lead">First</h2><p>Mid</p><h2>Second</h2>')
raise "renamed #{renamed.inspect}" unless renamed == '<p class="lead">First</p><p>Mid</p><p>Second</p>'

h = { a: 1, b: 2, c: 3 }
ret = ParityProbe.strip_keys(h)
raise "except! ret #{ret.inspect}" unless ret.equal?(h) && h == { a: 1 }

b1 = Board.create!(name: "alpha")
b2 = Board.create!(name: "beta")
c1 = Card.create!(board: b1, kind: "bug", label: "x", archived: false)
c2 = Card.create!(board: b1, kind: "bug", label: "x", archived: false)
c3 = Card.create!(board: b1, kind: "bug", label: "y", archived: true)
c4 = Card.create!(board: b2, kind: "feat", label: "z", archived: false)

grouped = ParityProbe.distinct_labels_by_kind
raise "grouped #{grouped.inspect}" unless grouped == { "bug" => 2, "feat" => 1 }

grouped_held = ParityProbe.distinct_labels_by_kind_held
raise "grouped_held #{grouped_held.inspect}" unless grouped_held == { "bug" => 2, "feat" => 1 }

# Chained select appends instead of overwriting
light_row = Card.light.where(id: c1.id).first
raise "light id=#{light_row.id.inspect} label=#{light_row.label.inspect}" unless light_row.id == c1.id && light_row.label == "x"
raise "light has kind?" if light_row.has_attribute?(:kind)

# Relation#find with block, multi-id, and 0-arg RecordNotFound
found = ParityProbe.find_with_block(b1, "y")
raise "find block #{found&.id}" unless found&.id == c3.id
pair = Card.order(:id).find(c1.id, c4.id)
raise "find multi #{pair.map(&:id).inspect}" unless pair.map(&:id) == [c1.id, c4.id]
begin
  Card.all.find
  raise "0-arg find did not raise"
rescue ActiveRecord::RecordNotFound
  # expected
end

# Preloader scope on scoped has_many (active_cards + Card.light)
loaded_boards = ParityProbe.preload_active_light(Board.order(:id).to_a)
raise "active_cards not loaded" unless loaded_boards.all?(&:active_cards_loaded?)
raise "b1 active labels #{loaded_boards[0].active_cards.map(&:label).inspect}" unless loaded_boards[0].active_cards.map(&:label) == ["x", "x"]
raise "b1 light still loaded kind" if loaded_boards[0].active_cards.first.has_attribute?(:kind)
raise "b2 active labels #{loaded_boards[1].active_cards.map(&:label).inspect}" unless loaded_boards[1].active_cards.map(&:label) == ["z"]

# Preloader scope on direct has_many
filtered_boards = ParityProbe.preload_filtered_cards(Board.order(:id).to_a, "feat")
raise "filtered has_many #{filtered_boards.map { |b| b.cards.map(&:label) }.inspect}" unless filtered_boards.map { |b| b.cards.map(&:label) } == [[], ["z"]]

# Preloader scope on belongs_to
filtered_cards = ParityProbe.preload_filtered_board(Card.where(id: [c1.id, c4.id]).order(:id).to_a, "alpha")
raise "filtered belongs_to #{filtered_cards.map { |c| c.board&.name }.inspect}" unless filtered_cards.map { |c| c.board&.name } == ["alpha", nil]

puts "ALL OK"
"#,
        )
        .assert_passes();
}
