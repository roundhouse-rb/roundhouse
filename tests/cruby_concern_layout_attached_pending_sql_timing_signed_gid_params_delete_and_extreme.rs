//! Wave 10 CRuby & shared compiler/runtime parity:
//! 1. Controller concern `included do layout "..." end` propagates to including controllers.
//! 2. CRuby skips `String#first`/`String#last` -> `ActiveSupport.string_first` grounding so
//!    dynamic JSON arrays typed as String still dispatch `Array#first`.
//! 3. CRuby `Db` measures real SQL elapsed duration for `sql.active_record` notifications
//!    and `Rails.root` resolves to `Dir.pwd` so `caller_locations` matches `Rails.root.join("app")`.
//! 4. `has_one_attached` stages `@<attr>_pending` on unsaved readers, `Blob.from_io_hash`
//!    persists `metadata:`/`identify:`, and `SignedGlobalID.parse(..., for: ActionText::Attachable::LOCATOR_NAME)&.find`
//!    resolves blobs.
//! 5. `BodyTyper` allows `as_json` on polymorphic unions under `native_object_extend` (CRuby/JRuby).
//! 6. File-bearing `<Resource>Params` synthesizes `#delete(key)`.
//! 7. `ActiveRecord::Relation#maximum`/`#minimum` accept qualified `"table.column"` expressions.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

#[test]
fn cruby_concern_layout_attached_pending_sql_timing_signed_gid_params_delete_and_extreme() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :boards do |t|
    t.string :name
    t.string :visibility
    t.timestamps
  end
  create_table :comments do |t|
    t.integer :board_id
    t.string :body
    t.integer :score
    t.timestamps
  end
  create_table :connectors do |t|
    t.string :name
    t.timestamps
  end
  create_table :active_storage_blobs do |t|
    t.string :key, null: false
    t.string :filename, null: false
    t.string :content_type
    t.text :metadata
    t.string :service_name, null: false
    t.bigint :byte_size, null: false
    t.string :checksum
    t.datetime :created_at, null: false
  end
  create_table :active_storage_attachments do |t|
    t.string :name, null: false
    t.string :record_type, null: false
    t.bigint :record_id, null: false
    t.bigint :blob_id, null: false
    t.datetime :created_at, null: false
  end
  create_table :active_storage_variant_records do |t|
    t.bigint :blob_id, null: false
    t.string :variation_digest, null: false
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/news", to: "news#index"
  resources :boards, only: [ :update ]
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
  has_many :comments
  has_one_attached :background_image
end
"#,
        )
        .write(
            "app/models/comment.rb",
            r#"class Comment < ApplicationRecord
  belongs_to :board
end
"#,
        )
        .write(
            "app/models/connector.rb",
            r#"class Connector < ApplicationRecord
  has_one_attached :binary
  attr_reader :seen_in_after_create
  after_create :inspect_binary

  def stage_binary(bytes, sha256)
    self.binary = {
      io: StringIO.new(bytes),
      filename: "tool.bin",
      content_type: "application/octet-stream",
      metadata: { "sha256" => sha256, "version" => 2 },
      identify: false,
    }
  end

  private

  def inspect_binary
    @seen_in_after_create = binary.attached?
  end
end
"#,
        )
        .write(
            "app/models/json_holder.rb",
            r#"class JsonHolder
  def self.serialize_all(items)
    items.map(&:as_json)
  end

  def self.extract_first_text(raw_json)
    parsed = JSON.parse(raw_json)
    parsed["content"].first["text"]
  end
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/concerns/vloops_area.rb",
            r#"module VloopsArea
  extend ActiveSupport::Concern

  included do
    layout "vloops"
  end
end
"#,
        )
        .write(
            "app/controllers/news_controller.rb",
            r#"class NewsController < ApplicationController
  include VloopsArea

  def index
  end
end
"#,
        )
        .write(
            "app/controllers/boards_controller.rb",
            r#"class BoardsController < ApplicationController
  def update
    board = Board.find(params[:id])
    attrs = board_params
    removed = attrs.delete(:visibility)
    board.update!(attrs)
    render plain: "name=#{board.name};removed=#{removed};vis=#{board.visibility}"
  end

  private

  def board_params
    params.require(:board).permit(:name, :visibility, :background_image)
  end
end
"#,
        )
        .write(
            "app/views/layouts/application.html.erb",
            "<!DOCTYPE html><body data-layout=\"application\"><%= yield %></body>\n",
        )
        .write(
            "app/views/layouts/vloops.html.erb",
            "<!DOCTYPE html><body data-layout=\"vloops\"><%= yield %></body>\n",
        )
        .write(
            "app/views/news/index.html.erb",
            "<main>News feed</main>\n",
        )
        .write(
            "test/controllers/news_controller_test.rb",
            r##"require "test_helper"

class NewsControllerTest < ActionDispatch::IntegrationTest
  test "concern included layout applies to controller" do
    get "/news"
    assert_response :success
    assert_includes response.body, 'data-layout="vloops"'
    refute_includes response.body, 'data-layout="application"'
  end

  test "file-bearing params supports delete" do
    board = Board.create!(name: "Old", visibility: "keep")
    patch "/boards/#{board.id}", params: { board: { name: "New", visibility: "secret" } }
    assert_response :success
    assert_equal "name=New;removed=secret;vis=keep", response.body
  end

  test "dynamic JSON Array#first and polymorphic as_json work on CRuby" do
    raw = JSON.generate({ "content" => [ { "type" => "text", "text" => "hello" } ] })
    assert_equal "hello", JsonHolder.extract_first_text(raw)
    assert_equal "h", "hello".first
    assert_equal "he", "hello".first(2)
    assert_equal "o", "hello".last
    assert_equal "lo", "hello".last(2)
    assert_equal "", "hello".first(0)
    assert_equal "", "".last

    b = Board.create!(name: "B1", visibility: "public")
    c = Comment.create!(board_id: b.id, body: "Hi", score: 7)
    serialized = JsonHolder.serialize_all([ b, c ])
    assert_equal 2, serialized.length
    assert_equal "B1", serialized[0]["name"]
    assert_equal "Hi", serialized[1]["body"]
  end

  test "unsaved has_one_attached pending blob exposes metadata, persists on save, and resolves via SignedGlobalID" do
    conn = Connector.new(name: "sap")
    conn.stage_binary("ELF-BYTES", "abc123")
    assert conn.binary.attached?
    assert_equal "abc123", conn.binary.metadata["sha256"]
    assert_equal 2, conn.binary.metadata["version"]

    conn.save!
    assert conn.seen_in_after_create, "expected after_create reader to preserve staged blob across ID transition"
    reloaded = Connector.find(conn.id)
    assert reloaded.binary.attached?
    assert_equal "abc123", reloaded.binary.metadata["sha256"]
    assert_equal "ELF-BYTES", reloaded.binary.download

    sgid = reloaded.binary.blob.attachable_sgid
    parsed = SignedGlobalID.parse(sgid, for: ActionText::Attachable::LOCATOR_NAME)
    assert parsed
    assert_equal reloaded.binary.blob.id, parsed.find.id
    assert_nil SignedGlobalID.parse(sgid, for: "wrong-purpose")
    # Regression: omitting `for:` defaults to "default" (does not accept attachable-purpose sgid).
    assert_nil SignedGlobalID.parse(sgid)
    default_sgid = GlobalID.signed("Board", Board.create!(name: "GidBoard", visibility: "public").id, "default")
    default_parsed = SignedGlobalID.parse(default_sgid)
    assert default_parsed
    assert_equal "GidBoard", default_parsed.find.name

    # Regression: registered custom GlobalID locator returning nil is terminal.
    b_custom = Board.create!(name: "BlockedByLocator", visibility: "private")
    GlobalID::Locator.use("blocked_app") { |_gid| nil }
    custom_parsed = SignedGlobalID.new("gid://blocked_app/Board/#{b_custom.id}")
    assert_nil custom_parsed.find

    # Regression: persisted record with staged pending blob clears pending on direct attach.
    reloaded.stage_binary("STAGED-V2", "v2sha")
    direct_blob = ActiveStorage::Blob.create_and_upload!(
      io: StringIO.new("DIRECT-V3"),
      filename: "v3.bin",
      content_type: "application/octet-stream"
    )
    reloaded.binary.attach(direct_blob)
    assert_equal "DIRECT-V3", reloaded.binary.download
  end

  test "SQL notifications carry positive durations and Rails.root matches caller_locations" do
    durations = []
    app_hits = []
    app_prefix = Rails.root.join("app").to_s
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |event|
      durations << event.duration
      if caller_locations.any? { |loc| loc.path.start_with?(app_prefix) }
        app_hits << event.payload[:sql]
      end
    end
    begin
      board = Board.create!(name: "Timed", visibility: "public")
      Comment.create!(board_id: board.id, body: "c1", score: 3)
      Comment.create!(board_id: board.id, body: "c2", score: 9)
      assert_equal 9, Board.joins(:comments).maximum("comments.score")
      assert_equal 3, Board.joins(:comments).minimum("comments.score")
      grouped = Board.joins(:comments).group("boards.id").maximum("comments.score")
      assert_equal({ board.id => 9 }, grouped)
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end
    assert durations.any? { |d| d > 0.0 }, "expected positive SQL duration, got #{durations.inspect}"
    assert app_hits.any?, "expected Rails.root (#{app_prefix}) to match app caller_locations"
  end

  test "a nested INSERT inside a sql.active_record subscriber does not clobber outer last_insert_rowid" do
    nested_board = nil
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |event|
      if event.payload[:sql].to_s.include?("OuterRow") && nested_board.nil?
        nested_board = Board.create!(name: "NestedFromSubscriber", visibility: "private")
      end
    end
    begin
      outer = Board.create!(name: "OuterRow", visibility: "public")
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end
    assert nested_board
    refute_equal nested_board.id, outer.id
    assert_equal "OuterRow", Board.find(outer.id).name
    assert_equal "NestedFromSubscriber", Board.find(nested_board.id).name
  end
end
"##,
        )
        .run_test("test/controllers/news_controller_test.rb");

    run.assert_passes();
}

#[test]
fn spinel_keeps_string_first_grounding_and_concern_layout() {
    let (emitted, errors) = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/news\", to: \"news#index\"\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/greeting.rb",
            "class Greeting\n  def self.initial(name)\n    name.to_s.first\n  end\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/concerns/vloops_area.rb",
            "module VloopsArea\n  extend ActiveSupport::Concern\n  included do\n    layout \"vloops\"\n  end\nend\n",
        )
        .write(
            "app/controllers/news_controller.rb",
            "class NewsController < ApplicationController\n  include VloopsArea\n  def index\n  end\nend\n",
        )
        .write(
            "app/views/layouts/vloops.html.erb",
            "<!DOCTYPE html><body data-layout=\"vloops\"><%= yield %></body>\n",
        )
        .write("app/views/news/index.html.erb", "<main>News</main>\n")
        .emit(BuildTarget::Spinel);

    assert!(errors.is_empty(), "{errors:?}");
    let greeting = std::fs::read_to_string(emitted.as_path().join("app/models/greeting.rb")).unwrap();
    assert!(
        greeting.contains("ActiveSupport.string_first"),
        "Spinel must still ground String#first:\n{greeting}"
    );
    let controller = std::fs::read_to_string(emitted.as_path().join("app/controllers/news_controller.rb")).unwrap();
    assert!(
        controller.contains("Views::Layouts.vloops"),
        "Spinel must propagate concern layout:\n{controller}"
    );
}
