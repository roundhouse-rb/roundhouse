#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

fn test_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "config/initializers/encryption.rb",
            r#"Rails.application.config.active_record.encryption.primary_key = "0123456789abcdef0123456789abcdef"
Rails.application.config.active_record.encryption.deterministic_key = "fedcba9876543210fedcba9876543210"
Rails.application.config.active_record.encryption.key_derivation_salt = "abcdef0123456789abcdef0123456789"
"#,
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
    t.integer "cards_count", default: 0, null: false
    t.integer "notes_total", default: 0, null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "cards", force: :cascade do |t|
    t.integer "board_id"
    t.string "title", null: false
    t.boolean "hidden", default: false, null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "notes", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "body", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "secrets", force: :cascade do |t|
    t.string "name", null: false
    t.text "config"
    t.text "det_config"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "active_storage_blobs", force: :cascade do |t|
    t.string "key", null: false
    t.string "filename", null: false
    t.string "content_type"
    t.text "metadata"
    t.string "service_name", null: false
    t.bigint "byte_size", null: false
    t.string "checksum"
    t.datetime "created_at", null: false
  end

  create_table "active_storage_attachments", force: :cascade do |t|
    t.string "name", null: false
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.bigint "blob_id", null: false
    t.datetime "created_at", null: false
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  resources :cards, only: [:create, :update]
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/board.rb",
            r#"class Board < ApplicationRecord
  has_many :cards
  has_many :notes
  has_one_attached :cover
end
"#,
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  belongs_to :board, optional: true, counter_cache: true

  def detach!
    update!(board: nil)
  end

  def as_json(options = nil)
    { "id" => id, "title" => title, "hidden" => hidden }
  end
end
"#,
        )
        .write(
            "app/models/note.rb",
            r#"class Note < ApplicationRecord
  belongs_to :board, counter_cache: :notes_total
end
"#,
        )
        .write(
            "app/models/secret.rb",
            r#"class Secret < ApplicationRecord
  serialize :config, coder: JSON
  encrypts :config
  serialize :det_config, coder: JSON
  encrypts :det_config, deterministic: true
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/cards_controller.rb",
            r#"class CardsController < ApplicationController
  HIDDEN_VALUES = { true => true, "true" => true, false => false, "false" => false }.freeze

  def create
    attrs = params.expect(card: [:title, :hidden, :board_id, { images: [] }])
    hidden = HIDDEN_VALUES.fetch(attrs[:hidden]) { false }
    images = Array(attrs[:images])
    image_types = images.map { |f| f.is_a?(ActionDispatch::Http::UploadedFile) ? f.original_filename : "not_file" }
    card = Card.create!(title: attrs[:title], hidden: hidden, board_id: attrs[:board_id].presence)
    render json: { id: card.id, title: card.title, hidden: card.hidden, board_id: card.board_id, images: image_types }
  end

  def update
    card = Card.find(params[:id])
    attrs = params.expect(card: [:hidden])
    hidden = HIDDEN_VALUES.fetch(attrs[:hidden]) do
      return render json: { error: "bad_hidden" }, status: :bad_request
    end
    card.update!(hidden: hidden)
    render json: { id: card.id, hidden: card.hidden }
  end
end
"#,
        )
        .write(
            "test/controllers/cards_controller_test.rb",
            r#"require "test_helper"

class CardsControllerTest < ActionDispatch::IntegrationTest
  test "counter_cache increments, decrements, and moves on belongs_to change" do
    b1 = Board.create!(name: "One")
    b2 = Board.create!(name: "Two")
    assert_equal "cards_count", Card.reflect_on_association(:board).counter_cache_column
    assert_equal "notes_total", Note.reflect_on_association(:board).counter_cache_column

    card = Card.create!(title: "A", board: b1)
    assert_equal 1, b1.reload.cards_count
    assert_equal 0, b2.reload.cards_count

    card.update!(board_id: b2.id)
    assert_equal 0, b1.reload.cards_count
    assert_equal 1, b2.reload.cards_count

    # Explicit assoc: nil rewrites to board_id: nil and decrements counter_cache.
    card.detach!
    assert_nil card.reload.board_id
    assert_equal 0, b2.reload.cards_count

    note = Note.create!(body: "N", board: b1)
    assert_equal 1, b1.reload.notes_total
    note.destroy!
    assert_equal 0, b1.reload.notes_total
  end

  test "serialize JSON combined with encrypts stores ciphertext and round-trips structured data" do
    secret = Secret.create!(name: "api", config: { "token" => "xyz", "scopes" => ["read", "write"] })
    raw = ActiveRecord.adapter.select_rows("SELECT config FROM secrets WHERE id = #{secret.id}").first["config"]
    assert raw.is_a?(String) && !raw.include?("xyz"), "expected encrypted payload, got #{raw.inspect}"

    reloaded = Secret.find(secret.id)
    assert_equal({ "token" => "xyz", "scopes" => ["read", "write"] }, reloaded.config)

    reloaded.config["token"] = "rotated"
    reloaded.save!
    assert_equal "rotated", Secret.find(secret.id).config["token"]

    det = Secret.create!(name: "det", det_config: "abc")
    assert_equal [det.id], Secret.where(det_config: "abc").pluck(:id)
  end

  test "test helper with default keywords and **overrides preserves keyword dispatch" do
    res = build_opts(change_lock: "1")
    assert_equal({}, res[:steps])
    assert_equal({ change_lock: "1" }, res[:overrides])
  end

  test "raw JSON string body and boolean/integer scalars work through params.expect" do
    board = Board.create!(name: "API")
    post "/cards",
         params: { card: { title: "From JSON", hidden: true, board_id: board.id } }.to_json,
         headers: { "Content-Type" => "application/json", "Accept" => "application/json" }
    assert_response :ok
    data = JSON.parse(response.body)
    assert_equal "From JSON", data["title"]
    assert_equal true, data["hidden"]
    assert_equal board.id, data["board_id"]

    patch "/cards/#{data["id"]}",
          params: { card: { hidden: false } }.to_json,
          headers: { "Content-Type" => "application/json", "Accept" => "application/json" }
    assert_response :ok
    assert_equal false, JSON.parse(response.body)["hidden"]
  end

  test "assert_difference and assert_no_difference support String, Array, Hash, and callable forms" do
    board = Board.create!(name: "Diff")
    expr = "Card.count"
    created = assert_difference(expr, 1) do
      Card.create!(title: "One", board: board)
    end
    assert_equal "One", created.title

    pairs = { "Card.count" => 1, "Note.count" => 1 }
    assert_difference(pairs) do
      Card.create!(title: "Two", board: board)
      Note.create!(body: "Note", board: board)
    end

    exprs = ["Card.count", "Note.count"]
    assert_no_difference(exprs) do
      board.name
    end
  end

  private

  def build_opts(steps: {}, **overrides)
    { steps: steps, overrides: overrides }
  end
end
"#,
        )
}

#[test]
fn as_json_on_model_and_union_produces_no_object_extension_gap() {
    let app = test_app()
        .write(
            "app/models/presenter.rb",
            r#"class Presenter
  def self.serialize_any(items)
    items.map(&:as_json)
  end
end
"#,
        )
        .write(
            "app/models/union_caller.rb",
            r#"class UnionCaller
  def self.run(card)
    items = [card, { "ok" => true }]
    Presenter.serialize_any(items)
  end
end
"#,
        );
    let errors = app.check_errors();
    let as_json_errors: Vec<_> = errors
        .iter()
        .filter(|e| e.to_string().contains("as_json"))
        .collect();
    assert!(as_json_errors.is_empty(), "unexpected as_json gaps: {as_json_errors:?}");
}

#[test]
fn cruby_wave9_integration_test_passes() {
    test_app()
        .run_test("test/controllers/cards_controller_test.rb")
        .assert_passes();
}

#[test]
fn cruby_file_field_blob_attachments_and_uploaded_scalar_list() {
    test_app()
        .run_ruby(
            r#"
require "json"
require_relative "app/models/board"
require_relative "app/models/card"
require_relative "app/controllers/cards_controller"

# 1. FormBuilder#file_field and Tags::FileField set multipart and render <input type="file">
view = ActionView::Base.new
board = Board.new(name: "Docs")
html = view.form_for(board, url: "/cards") do |f|
  f.file_field(:cover, accept: "image/png", direct_upload: false) +
    f.file_field(:files, multiple: true, include_hidden: true)
end
raise "missing multipart enctype: #{html}" unless html.include?('enctype="multipart/form-data"')
raise "missing cover file input: #{html}" unless html.include?('type="file"') && html.include?('name="board[cover]"')
raise "unexpected direct_upload attr: #{html}" if html.include?("direct_upload")
raise "missing hidden companion for multiple file_field: #{html}" unless html.include?('type="hidden"') && html.include?('name="board[files][]"')

# 2. ActiveStorage::Blob#attachments queries attachment rows
blob = ActiveStorage::Blob.create_and_upload!("hello", "a.txt", "text/plain")
raise "new blob should have no attachments" if blob.attachments.exists? || !blob.attachments.empty? || blob.attachments.count != 0

saved_board = Board.create!(name: "With Cover")
saved_board.cover.attach_blob(blob)
raise "attached blob should report attachments.exists?" unless blob.attachments.exists?
raise "expected 1 attachment, got #{blob.attachments.count}" unless blob.attachments.count == 1
raise "expected to_a length 1" unless blob.attachments.to_a.length == 1

# 3. Params.scalar_list keeps UploadedFile objects on CRuby even without static upload-array rewrite
upload = ActionDispatch::Http::UploadedFile.new("pngdata", "shot.png", "image/png")
ctrl = CardsController.new
ctrl.params = { "card" => { "title" => "Pic", "hidden" => false, "images" => [upload] } }
ctrl.create
parsed = JSON.parse(ctrl.body)
raise "expected UploadedFile preserved, got #{parsed.inspect}" unless parsed["images"] == ["shot.png"] && parsed["hidden"] == false

puts "PASS"
"#,
        )
        .assert_passes();
}
