//! Regression coverage for:
//!   1. `generates_token_for` resolving model-body constants in `expires_in:`
//!      (e.g. `COMMENT_FEED_TTL = 1.day; generates_token_for :comment_feed, expires_in: COMMENT_FEED_TTL`)
//!   2. CRuby (`--target ruby`) synthesized `has_one` builders (`build_<name>`,
//!      `create_<name>`, `create_<name>!`, `reload_<name>`) including dynamic/untyped
//!      receivers, kwargs/positional hashes/blocks, polymorphic `as:`, and caching.
//!   3. Strict-target `apply_has_one_builder_lowering` walking `app.test_modules`
//!      (so typed builder calls in tests are rewritten too) while skipping `has_one :through`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::analyze::Analyzer;
use roundhouse::emit::ruby::{emit_expr, emit_lowered_models};
use roundhouse::ingest::{ingest_model, ingest_schema, ingest_test_file};
use roundhouse::lower::apply_has_one_builder_lowering;
use roundhouse::App;

#[test]
fn cruby_has_one_builders_and_token_for_model_constants_run() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
    t.integer "parent_card_id"
  end

  create_table "cards", force: :cascade do |t|
    t.string "title", null: false
  end

  create_table "notes", force: :cascade do |t|
    t.string "body"
    t.integer "owner_id"
    t.string "owner_type"
  end
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";

    let board_rb = r#"class Board < ApplicationRecord
  COMMENT_FEED_TTL = 1.day
  SHORT_TTL = 30.minutes
  CHAINED_TTL = SHORT_TTL

  belongs_to :parent_card, class_name: "Card", optional: true

  generates_token_for :comment_feed, expires_in: COMMENT_FEED_TTL
  generates_token_for :short_feed, expires_in: Board::CHAINED_TTL

  validates :name, presence: true
end
"#;

    let card_rb = r#"class Card < ApplicationRecord
  has_one :subboard, class_name: "Board", foreign_key: :parent_card_id, dependent: :destroy
  has_one :note, as: :owner, dependent: :destroy

  def make_default_subboard!(name:)
    create_subboard!(name: name)
  end
end
"#;

    let note_rb = r#"class Note < ApplicationRecord
  belongs_to :owner, polymorphic: true
end
"#;

    let helper_rb = r#"class DynamicFactory
  def self.any_card(id)
    id > 0 ? Card.find(id) : nil
  end
end
"#;

    let assertions = r##"
Rails.secret_key_base = "test-secret"

# 1. generates_token_for with model-body constants
b = Board.create!(name: "Main")
t1 = b.generate_token_for(:comment_feed)
raise "expected token string" unless t1.is_a?(String) && !t1.empty?
found1 = Board.find_by_token_for(:comment_feed, t1)
raise "find_by_token_for failed: #{found1.inspect}" unless found1&.id == b.id
found1_bang = Board.find_by_token_for!(:comment_feed, t1)
raise "find_by_token_for! failed" unless found1_bang.id == b.id
raise "bad token should be nil" unless Board.find_by_token_for(:comment_feed, t1 + "x").nil?

t2 = b.generate_token_for(:short_feed)
raise "chained/qualified const token failed" unless Board.find_by_token_for(:short_feed, t2)&.id == b.id

# 2. has_one builders on dynamic/untyped receiver + kwargs + caching + reload
c1 = Card.create!(title: "Epic")
dyn = DynamicFactory.any_card(c1.id)
built = dyn.build_subboard(name: "Draft") { |sub| sub.name = "#{sub.name}!" }
raise "build_subboard should not persist" unless built.new_record?
raise "build_subboard block" unless built.name == "Draft!"
raise "build_subboard fk" unless built.parent_card_id == c1.id
raise "build_subboard caches association" unless dyn.subboard.equal?(built)
raise "reload_subboard clears cache" unless dyn.reload_subboard.nil?

sub = dyn.create_subboard!(name: "Checklist")
raise "create_subboard! persisted" unless sub.persisted? && sub.parent_card_id == c1.id
raise "create_subboard! caches" unless dyn.subboard&.id == sub.id

# Validation failure on create_subboard (non-bang) vs create_subboard! (bang)
c2 = Card.create!(title: "Validation")
invalid = c2.create_subboard(name: "")
raise "create_subboard should return unsaved record" unless invalid.new_record?
raised = false
begin
  c2.create_subboard!(name: "")
rescue ActiveRecord::RecordInvalid
  raised = true
end
raise "create_subboard! must raise RecordInvalid" unless raised

# Positional hash + string keys + implicit self inside model
c3 = Card.create!(title: "Implicit")
sub3 = c3.make_default_subboard!(name: "FromSelf")
raise "implicit self builder failed" unless sub3.persisted? && sub3.parent_card_id == c3.id

c4 = Card.create!(title: "HashArg")
sub4 = c4.create_subboard!({ "name" => "StringKeys", "parent_card_id" => 99999 })
raise "string key hash + fk override failed: #{sub4.parent_card_id}" unless sub4.name == "StringKeys" && sub4.parent_card_id == c4.id

# Polymorphic has_one ..., as: :owner
note = c1.create_note!(body: "Hello")
raise "polymorphic note failed: #{note.owner_type} #{note.owner_id}" unless note.owner_type == "Card" && note.owner_id == c1.id
raise "polymorphic reload failed" unless c1.reload_note&.id == note.id

puts "PASS has_one_builders_and_token_for_const"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/board.rb", board_rb)
        .write("app/models/card.rb", card_rb)
        .write("app/models/note.rb", note_rb)
        .write("app/models/dynamic_factory.rb", helper_rb)
        .run_ruby(assertions);

    run.assert_passes();
    assert!(
        run.stdout.contains("PASS has_one_builders_and_token_for_const"),
        "unexpected stdout:\n{}",
        run.stdout
    );
}

#[test]
fn strict_has_one_builder_lowering_rewrites_test_modules() {
    let schema = ingest_schema(
        br#"
ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "cards", force: :cascade do |t|
    t.string "title"
  end

  create_table "boards", force: :cascade do |t|
    t.string "name"
    t.integer "parent_card_id"
  end
end
"#,
        "db/schema.rb",
    )
    .expect("ingest schema");

    let mut app = App::new();
    for (src, path) in [
        (
            "class Card < ApplicationRecord\n  has_one :subboard, class_name: \"Board\", foreign_key: :parent_card_id\nend\n",
            "app/models/card.rb",
        ),
        (
            "class Board < ApplicationRecord\n  belongs_to :parent_card, class_name: \"Card\"\nend\n",
            "app/models/board.rb",
        ),
    ] {
        let model = ingest_model(src.as_bytes(), path, &schema, &Default::default())
            .expect("ingest model")
            .expect("model recognized");
        app.models.push(model);
    }
    app.schema = schema;

    let test_src = r#"
class CardTest < ActiveSupport::TestCase
  test "creates subboard" do
    card = Card.create!(title: "Epic")
    card.create_subboard!(name: "Child")
  end
end
"#;
    let tm = ingest_test_file(test_src.as_bytes(), "test/models/card_test.rb")
        .expect("ingest test module")
        .expect("test module recognized");
    app.test_modules.push(tm);

    Analyzer::new(&app).analyze(&mut app);
    apply_has_one_builder_lowering(&mut app);

    let test_out = emit_expr(&app.test_modules[0].tests[0].body);
    let models_out: String = emit_lowered_models(&app)
        .into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect();
    assert!(
        !test_out.contains("create_subboard!"),
        "strict lowering must rewrite typed has_one builders in test modules:\n{test_out}"
    );
    assert!(
        test_out.contains("Board.create!") && test_out.contains("parent_card_id: card.id"),
        "expected Board.create!(parent_card_id: card.id, name: \"Child\"):\n{test_out}"
    );
    assert!(
        !models_out.contains("def create_subboard!"),
        "non-native_library_keywords models must not synthesize keyword-splat builders:\n{models_out}"
    );
}

// A held NOT NULL owner key is read through its reader (the ivar is `@source_id_raw`), and the builders sit in the
// model's generated association module, below its concerns: a concern's `build_<name>` overrides one, and its
// `create_<name>` reaches one through `super`.
#[test]
fn cruby_has_one_builders_read_a_held_owner_key_and_keep_a_concerns_override() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "accounts", force: :cascade do |t|
    t.integer "source_id", null: false
  end

  create_table "profiles", force: :cascade do |t|
    t.integer "account_source_id"
  end
end
"#;
    let account_rb = r#"class Account < ApplicationRecord
  include ProfileBuilding

  validates :source_id, presence: true
  has_one :profile, primary_key: :source_id, foreign_key: :account_source_id
end
"#;
    let concern_rb = r#"module ProfileBuilding
  extend ActiveSupport::Concern

  def build_profile(attrs = {})
    "concern"
  end

  def create_profile(attrs = {})
    super.tap { |p| p.account_source_id += 1 }
  end
end
"#;
    let assertions = r#"
a = Account.create!(source_id: 42)
raise "concern override shadowed: #{a.build_profile.inspect}" unless a.build_profile == "concern"
p = a.create_profile
raise "owner key through a concern's super: #{p.account_source_id.inspect}" unless p.account_source_id == 43
raise "builders sit below the concern: #{Account.ancestors.first(3).inspect}" unless Account.ancestors.index(ProfileBuilding) < Account.ancestors.index(Account::GeneratedAssociationMethods)
puts "PASS held owner key and concern override"
"#;
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/models/account.rb", account_rb)
        .write("app/models/concerns/profile_building.rb", concern_rb)
        .write("app/models/profile.rb", "class Profile < ApplicationRecord\nend\n")
        .run_ruby(assertions);
    run.assert_passes();
    assert!(run.stdout.contains("PASS held owner key and concern override"), "{}", run.stdout);
}
