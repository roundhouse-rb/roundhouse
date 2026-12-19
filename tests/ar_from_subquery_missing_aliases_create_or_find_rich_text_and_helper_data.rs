//! Regression coverage for six ActiveRecord / ActionText / Helper runtime
//! parity fixes:
//!   1. Two-argument `Relation#from(subquery, alias)` / `Base.from(...)`
//!   2. `where.missing(:assoc)` and `where.associated(:assoc)` (including self-
//!      colliding target tables and dynamic relation receivers)
//!   3. Chained model-returning methods (`board.wip_board.members.find_by`) on
//!      ambiguous `has_many` names (`Board` and `Team` both declaring `:members`)
//!   4. Dynamically selected SQL aliases on dynamic relations (`record.alias`,
//!      `record[:alias]`, `record.has_attribute?`, and `record.try(:alias)`
//!      returning the alias when selected and `nil` when absent)
//!   5. `create_or_find_by` / `create_or_find_by!` yielding to its block and
//!      lazily-built `has_rich_text` not reporting `will_save_change_to_body?`
//!   6. Nested classes (`Data.define`) inside `app/helpers/*_helper.rb` keeping
//!      their instance methods instead of being flattened into module functions

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn ar_from_subquery_missing_aliases_create_or_find_rich_text_and_helper_data() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
    t.integer "parent_card_id"
  end

  create_table "board_members", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "email", null: false
  end

  create_table "teams", force: :cascade do |t|
    t.string "name", null: false
  end

  create_table "team_members", force: :cascade do |t|
    t.integer "team_id", null: false
    t.string "email", null: false
  end

  create_table "cards", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "body", null: false
    t.string "kind", default: "a", null: false
  end

  create_table "loops", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "title", null: false
  end

  create_table "board_visits", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "email", null: false
    t.string "visited_at", null: false
  end

  create_table "action_text_rich_texts", force: :cascade do |t|
    t.string "name", null: false
    t.text "body"
    t.string "record_type", null: false
    t.integer "record_id", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";

    let board_rb = r#"class Board < ApplicationRecord
  belongs_to :parent_card, class_name: "Card", optional: true
  has_many :cards
  has_many :members, class_name: "BoardMember"
  has_one :loop

  def wip_board
    parent_card ? parent_card.board.wip_board : self
  end
end
"#;

    let board_member_rb = "class BoardMember < ApplicationRecord\n  belongs_to :board\nend\n";
    let team_rb = "class Team < ApplicationRecord\n  has_many :members, class_name: \"TeamMember\"\nend\n";
    let team_member_rb = "class TeamMember < ApplicationRecord\n  belongs_to :team\nend\n";
    let loop_rb = "class Loop < ApplicationRecord\n  belongs_to :board\nend\n";

    let card_rb = r##"class Card < ApplicationRecord
  belongs_to :board
  has_one :subboard, class_name: "Board", foreign_key: :parent_card_id
  has_rich_text :content

  before_validation :sync_content_and_body
  validates :body, presence: true

  private

  def sync_content_and_body
    if content.will_save_change_to_body?
      self.body = content.to_plain_text
    elsif will_save_change_to_body?
      self.content = "<p>#{body}</p>"
    end
  end
end
"##;

    let visit_rb = r#"class BoardVisit < ApplicationRecord
  belongs_to :board
  validates :email, :visited_at, presence: true
end
"#;

    let service_rb = r##"class ProbeService
  def self.find_member(board, email)
    board.wip_board.members.find_by(email: email)
  end

  def self.open_boards
    Board.all
  end

  def self.boards_without_loop
    open_boards.where.missing(:loop).order(:id).map(&:name)
  end

  def self.boards_with_loop
    open_boards.where.associated(:loop).order(:id).map(&:name)
  end

  def self.leaf_cards
    Card.joins(:board).where.missing(:subboard).order(:id).map(&:id)
  end

  def self.cards_with_computed_tag(rel)
    expr = "'computed'"
    rel.select("cards.*", "#{expr} AS computed_tag").order(:id).to_a
  end

  def self.read_computed_tag(card)
    card.try(:computed_tag)
  end
end
"##;

    let helper_rb = r#"module TagFieldHelper
  TagFieldOption = Data.define(:label, :about) do
    def search_text
      [label, about].compact.join(" ").downcase
    end
  end

  def tag_field_option(label:, about: nil)
    TagFieldOption.new(label: label, about: about)
  end
end
"#;

    let probe = r##"
b1 = Board.create!(name: "Alpha")
b2 = Board.create!(name: "Beta")
Loop.create!(board: b1, title: "Alpha Loop")
c1 = Card.create!(board: b1, body: "First card", kind: "a")
c2 = Card.create!(board: b1, body: "First card", kind: "a")
c3 = Card.create!(board: b2, body: "Other card", kind: "b")
sub = Board.create!(name: "Sub", parent_card: c1)
bm = BoardMember.create!(board: b1, email: "alice@example.com")

# 1. 2-arg Relation#from(subquery, alias) and Base.from(subquery, alias)
distinct_count = Card.from(Card.where(kind: "a").select(:body).distinct, :cards).count
raise "expected 1, got #{distinct_count}" unless distinct_count == 1
sub_names = Card.from(Card.where(kind: "b").select(:body), :sub).select("sub.body").map(&:body)
raise "expected ['Other card'], got #{sub_names.inspect}" unless sub_names == ["Other card"]

# 2. where.missing & where.associated (dynamic receiver + self-colliding table join)
raise "missing loop: #{ProbeService.boards_without_loop.inspect}" unless ProbeService.boards_without_loop == ["Beta", "Sub"]
raise "associated loop: #{ProbeService.boards_with_loop.inspect}" unless ProbeService.boards_with_loop == ["Alpha"]
leaf_cards = ProbeService.leaf_cards
raise "missing subboard: #{leaf_cards.inspect}" unless leaf_cards == [c2.id, c3.id]

# 3. Chained model-returning method on ambiguous has_many :members
found = ProbeService.find_member(sub, "alice@example.com")
raise "expected BoardMember #{bm.id}, got #{found.inspect}" unless found && found.id == bm.id

# 4. Dynamic selected aliases + try(:computed_tag)
loaded = ProbeService.cards_with_computed_tag(Card.where(id: c1.id)).first
raise "alias method: #{loaded.computed_tag.inspect}" unless loaded.computed_tag == "computed"
raise "alias []: #{loaded[:computed_tag].inspect}" unless loaded[:computed_tag] == "computed"
raise "has_attribute?" unless loaded.has_attribute?(:computed_tag)
raise "try present: #{ProbeService.read_computed_tag(loaded).inspect}" unless ProbeService.read_computed_tag(loaded) == "computed"
plain = Card.find(c1.id)
raise "try absent: #{ProbeService.read_computed_tag(plain).inspect}" unless ProbeService.read_computed_tag(plain).nil?
raise "respond_to? absent" if plain.respond_to?(:computed_tag)

# 5a. create_or_find_by! block
v = BoardVisit.create_or_find_by!(board_id: b1.id, email: "alice@example.com") { |nv| nv.visited_at = "2026-12-19" }
raise "visit not persisted or wrong visited_at: #{v.visited_at.inspect}" unless v.persisted? && v.visited_at == "2026-12-19"

# 5b. has_rich_text lazy build does not mark body changed
raise "MCP body wiped: #{c1.body.inspect}" unless c1.body == "First card"
raise "MCP content not synced: #{c1.content.to_plain_text.inspect}" unless c1.content.to_plain_text.include?("First card")
c4 = Card.create!(board: b1, content: "<p>Rich editor text</p>")
raise "Rich body not synced: #{c4.body.inspect}" unless c4.body.include?("Rich editor text")

# 6. Nested Data.define inside app/helpers/*_helper.rb keeps instance methods
opt = TagFieldHelper.tag_field_option(label: "Backend", about: "API")
raise "search_text: #{opt.search_text.inspect}" unless opt.search_text == "backend api"

puts "ALL_OK"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("app/models/application_record.rb", app_record)
        .write("app/models/board.rb", board_rb)
        .write("app/models/board_member.rb", board_member_rb)
        .write("app/models/team.rb", team_rb)
        .write("app/models/team_member.rb", team_member_rb)
        .write("app/models/card.rb", card_rb)
        .write("app/models/loop.rb", loop_rb)
        .write("app/models/board_visit.rb", visit_rb)
        .write("app/services/probe_service.rb", service_rb)
        .write("app/helpers/tag_field_helper.rb", helper_rb)
        .run_ruby(probe);

    run.assert_passes();
    assert!(
        run.stdout.contains("ALL_OK"),
        "expected ALL_OK:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
