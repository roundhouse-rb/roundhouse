//! Regression coverage for three ActiveRecord / ActiveSupport runtime fixes:
//!   1. `Relation#order(:id)` qualifies symbol columns belonging to the model's
//!      table (`"boards"."id"`), avoiding SQLite ambiguous column errors on JOINs
//!   2. `Relation#pluck` (single, multi, splatted, and `pluck_sql`) casts schema
//!      temporal/boolean/decimal columns via `cast_schema_value`
//!   3. `String#squish` on dynamic / untyped receivers (and frozen strings / SafeString)

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn ar_order_symbol_pluck_schema_cast_and_string_squish() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
    t.integer "parent_card_id"
  end

  create_table "cards", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "title", null: false
  end

  create_table "card_events", force: :cascade do |t|
    t.integer "card_id", null: false
    t.integer "board_id", null: false
    t.boolean "done", default: false, null: false
    t.datetime "created_at", null: false
  end
end
"#;

    let routes = "Rails.application.routes.draw do\nend\n";
    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";

    let board_rb = r#"class Board < ApplicationRecord
  has_many :cards

  def self.child_pairs(parent_board_ids)
    joins("INNER JOIN cards ON cards.id = boards.parent_card_id")
      .where(cards: { board_id: parent_board_ids })
      .order(:id)
      .pluck(:id, "cards.board_id")
  end
end
"#;

    let card_rb = r#"class Card < ApplicationRecord
  belongs_to :board
  MARKUP = [ [/\*+/, ""] ].freeze

  def preview_text(raw)
    MARKUP.reduce(raw) { |plain, (pat, rep)| plain.gsub(pat, rep) }.squish
  end
end
"#;

    let card_event_rb = r#"class CardEvent < ApplicationRecord
  belongs_to :card
  belongs_to :board
  FIELDS = [ :id, :card_id, :done, :created_at ].freeze

  def self.chronological_rows(card_id)
    where(card_id: card_id).order(:created_at, :id).pluck(*FIELDS)
  end

  def self.times_with_board_name(card_id)
    joins(:board).where(card_id: card_id).order(:id).pluck(:created_at, Arel.sql("boards.name"))
  end
end
"#;

    let probe = r##"
parent = Board.create!(name: "Parent")
card = Card.create!(board: parent, title: "Launch")
child = Board.create!(name: "Child", parent_card_id: card.id)

# 1. Qualified order(:id) across JOIN with another table that also has `id`
pairs = Board.child_pairs([parent.id])
raise "expected [[#{child.id}, #{parent.id}]], got #{pairs.inspect}" unless pairs == [[child.id, parent.id]]

# 2. Pluck schema type-casting for datetime + boolean (splat, single, pluck_sql)
t1 = Time.utc(2026, 12, 18, 10, 0, 0)
t2 = Time.utc(2026, 12, 18, 10, 5, 30)
CardEvent.create!(card: card, board: parent, done: false, created_at: t1)
CardEvent.create!(card: card, board: parent, done: true, created_at: t2)

rows = CardEvent.chronological_rows(card.id)
raise "expected 2 rows, got #{rows.inspect}" unless rows.size == 2
raise "expected false/true booleans, got #{rows.map { |r| r[2] }.inspect}" unless rows[0][2] == false && rows[1][2] == true
raise "expected Time instances, got #{rows.map { |r| r[3].class }.inspect}" unless rows[0][3].is_a?(Time) && rows[1][3].is_a?(Time)
delta = (rows[1][3] - rows[0][3]).to_i
raise "expected 330s delta, got #{delta}" unless delta == 330

single_times = CardEvent.where(card_id: card.id).order(:created_at).pluck(:created_at)
raise "expected single pluck Time, got #{single_times.inspect}" unless single_times.all? { |t| t.is_a?(Time) }

sql_rows = CardEvent.times_with_board_name(card.id)
raise "expected pluck_sql Time + name, got #{sql_rows.inspect}" unless sql_rows.first[0].is_a?(Time) && sql_rows.first[1] == "Parent"

# 3. String#squish on dynamic / untyped receiver, frozen String, and SafeString
got = card.preview_text("  **Hello**\n\t  world  ")
raise "expected 'Hello world', got #{got.inspect}" unless got == "Hello world"
frozen_got = "  foo\n  bar  ".freeze.squish
raise "expected 'foo bar', got #{frozen_got.inspect}" unless frozen_got == "foo bar"
safe_got = "  <b>hi</b>  ".html_safe.squish
raise "expected unsafe squished copy, got #{safe_got.inspect} safe=#{safe_got.html_safe?}" unless safe_got == "<b>hi</b>" && !safe_got.html_safe?

puts "ALL_OK"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/board.rb", board_rb)
        .write("app/models/card.rb", card_rb)
        .write("app/models/card_event.rb", card_event_rb)
        .run_ruby(probe);

    run.assert_passes();
    assert!(
        run.stdout.contains("ALL_OK"),
        "expected ALL_OK:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
