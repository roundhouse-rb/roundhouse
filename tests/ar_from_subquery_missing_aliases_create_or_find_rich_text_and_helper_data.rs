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

  create_table "tenant_docs", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "tenant", null: false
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
  has_many :kind_a_cards, -> { where(kind: "a") }, class_name: "Card"
  has_many :quoted_literal_cards, -> { where(kind: '"quoted_literal_cards"') }, class_name: "Card"
  has_many :members, class_name: "BoardMember"
  has_many :subboards, through: :cards, source: :subboard
  has_many :tenant_docs
  has_one :loop

  def wip_board
    parent_card ? parent_card.board.wip_board : self
  end
end
"#;

    let tenant_doc_rb = r#"class TenantDoc < ApplicationRecord
  belongs_to :board
  default_scope { where(tenant: TenantCtx.current) }
end
"#;

    let tenant_ctx_rb = r#"class TenantCtx
  def self.current
    "t1"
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

  def self.boards_joined_and_associated_cards
    Board.joins(:cards).where.associated(:cards).distinct.order(:id).map(&:name)
  end

  def self.boards_joined_and_associated_cards_multiplicity
    Board.joins(:cards).where.associated(:cards).order(:id).map(&:name)
  end

  def self.boards_left_joined_and_missing_cards
    Board.left_joins(:cards).where.missing(:cards).order(:id).map(&:name)
  end

  def self.boards_joined_and_missing_cards
    Board.joins(:cards).where.missing(:cards).order(:id).map(&:name)
  end

  def self.boards_joined_and_associated_kind_a_cards_multiplicity
    Board.joins(:kind_a_cards).where.associated(:kind_a_cards).order(:id).map(&:name)
  end

  def self.boards_joined_cards_and_missing_kind_a_cards
    Board.joins(:cards).where.missing(:kind_a_cards).order(:id).map(&:name)
  end

  def self.boards_joined_and_missing_kind_a_cards
    Board.joins(:kind_a_cards).where.missing(:kind_a_cards).order(:id).map(&:name)
  end

  def self.boards_colliding_alias_with_quoted_scope
    Board.joins('LEFT OUTER JOIN loops "quoted_literal_cards" ON "quoted_literal_cards".board_id = boards.id')
      .where.associated(:quoted_literal_cards).order(:id).map(&:name)
  end

  def self.boards_missing_through
    Board.where.missing(:subboards).to_a
  end

  def self.boards_missing_dynamic_default_scope
    Board.where.missing(:tenant_docs).to_a
  end

  def self.cards_with_computed_tag(rel)
    expr = "'computed'"
    rel.select("cards.*", "#{expr} AS computed_tag").order(:id).to_a
  end

  def self.cards_with_static_alias
    Card.select("cards.*, 1 AS static_alias").order(:id).to_a
  end

  def self.read_computed_tag(card)
    card.try(:computed_tag)
  end

  def self.read_static_alias(card)
    card.try(:static_alias)
  end

  def self.try_missing_with_side_effect(card)
    counter = 0
    val = card.try(:no_such_alias, counter += 1)
    [val, counter]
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

# 2b. Existing join + where.associated / where.missing reuses matching join without multiplying rows
joined_assoc = ProbeService.boards_joined_and_associated_cards
raise "joins + associated failed: #{joined_assoc.inspect}" unless joined_assoc == ["Alpha", "Beta"]
joined_mult = ProbeService.boards_joined_and_associated_cards_multiplicity
raise "joins + associated multiplied rows: #{joined_mult.inspect}" unless joined_mult == ["Alpha", "Alpha", "Beta"]
left_missing = ProbeService.boards_left_joined_and_missing_cards
raise "left_joins + missing failed: #{left_missing.inspect}" unless left_missing == ["Sub"]
inner_missing = ProbeService.boards_joined_and_missing_cards
raise "joins + missing failed: #{inner_missing.inspect}" unless inner_missing == []
scoped_mult = ProbeService.boards_joined_and_associated_kind_a_cards_multiplicity
raise "scoped joins + associated multiplied rows: #{scoped_mult.inspect}" unless scoped_mult == ["Alpha", "Alpha"]
cross_scoped_missing = ProbeService.boards_joined_cards_and_missing_kind_a_cards
raise "unscoped joins + scoped missing wrongly reused join: #{cross_scoped_missing.inspect}" unless cross_scoped_missing == ["Beta"]
same_scoped_missing = ProbeService.boards_joined_and_missing_kind_a_cards
raise "scoped joins + scoped missing failed: #{same_scoped_missing.inspect}" unless same_scoped_missing == []
Card.create!(board: b2, body: "Literal card", kind: '"quoted_literal_cards"')
quoted_lit = ProbeService.boards_colliding_alias_with_quoted_scope
raise "alias collision rewrote SQL string literal: #{quoted_lit.inspect}" unless quoted_lit == ["Beta"]
through_err = begin
  ProbeService.boards_missing_through
  nil
rescue ArgumentError => e
  e
end
raise "expected ArgumentError for through missing, got #{through_err.inspect}" if through_err.nil?
dyn_err = begin
  ProbeService.boards_missing_dynamic_default_scope
  nil
rescue ArgumentError => e
  e
end
raise "expected ArgumentError for dynamic default_scope missing, got #{dyn_err.inspect}" if dyn_err.nil?

# 3. Chained model-returning method on ambiguous has_many :members
found = ProbeService.find_member(sub, "alice@example.com")
raise "expected BoardMember #{bm.id}, got #{found.inspect}" unless found && found.id == bm.id

# 4. Dynamic & static selected aliases + try(:computed_tag / :static_alias) + reload invalidation + arg eval
loaded = ProbeService.cards_with_computed_tag(Card.where(id: c1.id)).first
raise "alias method: #{loaded.computed_tag.inspect}" unless loaded.computed_tag == "computed"
raise "alias []: #{loaded[:computed_tag].inspect}" unless loaded[:computed_tag] == "computed"
raise "has_attribute?" unless loaded.has_attribute?(:computed_tag)
raise "try present: #{ProbeService.read_computed_tag(loaded).inspect}" unless ProbeService.read_computed_tag(loaded) == "computed"
loaded.reload
raise "reload must clear selected alias" if loaded.has_attribute?(:computed_tag) || loaded.respond_to?(:computed_tag)
plain = Card.find(c1.id)
raise "try absent: #{ProbeService.read_computed_tag(plain).inspect}" unless ProbeService.read_computed_tag(plain).nil?
raise "respond_to? absent" if plain.respond_to?(:computed_tag)
static_loaded = ProbeService.cards_with_static_alias.first
raise "static alias present: #{ProbeService.read_static_alias(static_loaded).inspect}" unless ProbeService.read_static_alias(static_loaded) == 1
raise "static alias absent on plain find: #{ProbeService.read_static_alias(plain).inspect}" unless ProbeService.read_static_alias(plain).nil?
raise "try arg side effect: #{ProbeService.try_missing_with_side_effect(plain).inspect}" unless ProbeService.try_missing_with_side_effect(plain) == [nil, 1]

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
        .write("app/models/tenant_doc.rb", tenant_doc_rb)
        .write("app/models/tenant_ctx.rb", tenant_ctx_rb)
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
