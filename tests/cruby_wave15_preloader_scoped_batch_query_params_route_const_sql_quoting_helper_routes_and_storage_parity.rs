//! Wave 15 CRuby compiler & runtime parity regressions:
//! - Scoped & polymorphic `has_many` / `has_one` preloading via `Preloader` / `includes`
//! - Same-target `belongs_to` batching into a single `IN (...)` query in `preload_associations`
//! - Integration `GET`/`HEAD` `params:` populating `env["QUERY_STRING"]` & `request.query_parameters`
//! - Route helper query options not projecting bare constants (e.g. `PageConfig::PAGE_SIZE`) with `.id`
//! - Helper modules delegating dynamic `public_send("*_path")` calls to `RouteHelpers`
//! - Double-quoted identifiers in `UPDATE "table" SET "col" = ...` (`touch` / `update!`)
//! - Rails-style `Relation#pluck` table quoting & omitting `AS vN` on unambiguous columns
//! - `sql.active_record` notifications always carrying `payload[:binds]` with `.value`
//! - Singleton `ActiveStorage::Blob.service`, IO `service.upload(key, io, checksum:)`, and `service_upload.active_storage`
//! - `Date.tomorrow` / `Date.yesterday`
//! - Unmatched integration routes returning 404 under `config.action_dispatch.show_exceptions = :rescuable`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_wave15_all_fixes_end_to_end() {
    let run = emit_and_run::empty_app()
        .write(
            "config/application.rb",
            "module Wave15App\n  class Application < Rails::Application\n  end\nend\n",
        )
        .write(
            "config/environments/test.rb",
            r#"Rails.application.configure do
  config.action_dispatch.show_exceptions = :rescuable
end
"#,
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :boards do |t|
    t.string :name
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :cards do |t|
    t.integer :board_id, null: false
    t.string :body
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :comments do |t|
    t.integer :card_id, null: false
    t.string :body
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :decisions do |t|
    t.integer :card_id, null: false
    t.string :question
    t.datetime :resolved_at
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :markers do |t|
    t.string :subject_type, null: false
    t.integer :subject_id, null: false
    t.string :label
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :connectors do |t|
    t.string :name
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :boxes do |t|
    t.integer :github_connector_id
    t.integer :slack_connector_id
    t.integer :linear_connector_id
    t.datetime :created_at
    t.datetime :updated_at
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
    t.integer :record_id, null: false
    t.integer :blob_id, null: false
    t.datetime :created_at, null: false
  end

  create_table :active_storage_variant_records do |t|
    t.integer :blob_id, null: false
    t.string :variation_digest, null: false
  end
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
  has_many :cards, dependent: :destroy
end
"#,
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  belongs_to :board
  has_many :comments, -> { order(:id) }, dependent: :destroy
  has_one :open_decision, -> { open }, class_name: "Decision"
  has_many :markers, as: :subject, dependent: :destroy
end
"#,
        )
        .write(
            "app/models/comment.rb",
            r#"class Comment < ApplicationRecord
  belongs_to :card, touch: true
end
"#,
        )
        .write(
            "app/models/decision.rb",
            r#"class Decision < ApplicationRecord
  belongs_to :card
  scope :open, -> { where(resolved_at: nil) }
end
"#,
        )
        .write(
            "app/models/marker.rb",
            r#"class Marker < ApplicationRecord
  belongs_to :subject, polymorphic: true
end
"#,
        )
        .write(
            "app/models/connector.rb",
            "class Connector < ApplicationRecord\nend\n",
        )
        .write(
            "app/models/box.rb",
            r#"class Box < ApplicationRecord
  belongs_to :github_connector, class_name: "Connector", optional: true
  belongs_to :slack_connector, class_name: "Connector", optional: true
  belongs_to :linear_connector, class_name: "Connector", optional: true
end
"#,
        )
        .write(
            "app/models/page_config.rb",
            "class PageConfig\n  PAGE_SIZE = 25\nend\n",
        )
        .write(
            "app/helpers/memory_pages_helper.rb",
            r##"module MemoryPagesHelper
  def page_link_for(prefix, board)
    public_send("#{prefix}_page_path", board)
  end
end
"##,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/boards/:id/page", to: "boards#show", as: :board_page
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/boards_controller.rb",
            r#"class BoardsController < ApplicationController
  def show
    board = Board.find(params[:id])
    render json: {
      id: board.id,
      qs: request.query_string,
      qp_keys: request.query_parameters.keys.sort,
      mostrar: request.query_parameters["mostrar"],
      helper_path: MemoryPagesHelper.page_link_for("board", board)
    }
  end
end
"#,
        )
        .write(
            "test/models/wave15_test.rb",
            r##"require "test_helper"

class Wave15Test < ActionDispatch::IntegrationTest
  def collect_sqls
    sqls = []
    cb = ->(*, payload) { sqls << payload unless payload[:cached] || payload[:name] == "SCHEMA" }
    ActiveSupport::Notifications.subscribed(cb, "sql.active_record") { yield }
    sqls
  end

  test "scoped has_many, scoped has_one, and polymorphic has_many preload in constant queries" do
    board = Board.create!(name: "Main")
    cards = 4.times.map do |i|
      c = board.cards.create!(body: "Card #{i}")
      c.comments.create!(body: "First #{i}")
      c.comments.create!(body: "Second #{i}")
      Decision.create!(card: c, question: "Closed #{i}", resolved_at: Time.now)
      Decision.create!(card: c, question: "Open #{i}")
      Marker.create!(subject_type: "Card", subject_id: c.id, label: "m#{i}")
      c
    end

    fresh = Card.where(id: cards.map(&:id)).order(:id).to_a
    sqls = collect_sqls do
      ActiveRecord::Associations::Preloader.new(
        records: fresh,
        associations: [ :comments, :open_decision, :markers ]
      ).call
    end
    assert_equal 3, sqls.size

    after = collect_sqls do
      fresh.each_with_index do |c, i|
        assert_equal [ "First #{i}", "Second #{i}" ], c.comments.map(&:body)
        assert_equal "Open #{i}", c.open_decision.question
        assert_equal [ "m#{i}" ], c.markers.map(&:label)
      end
    end
    assert_equal 0, after.size
  end

  test "same-target belongs_to associations batch into one IN query" do
    c1 = Connector.create!(name: "gh")
    c2 = Connector.create!(name: "sl")
    c3 = Connector.create!(name: "ln")
    box = Box.create!(github_connector: c1, slack_connector: c2, linear_connector: c3)

    fresh = Box.find(box.id)
    sqls = collect_sqls do
      ActiveRecord::Associations::Preloader.new(
        records: [ fresh ],
        associations: [ :github_connector, :slack_connector, :linear_connector ]
      ).call
    end
    assert_equal 1, sqls.size
    assert sqls.first[:sql].start_with?('SELECT "connectors".* FROM "connectors"'), sqls.first[:sql]
    after = collect_sqls do
      assert_equal "gh", fresh.github_connector.name
      assert_equal "sl", fresh.slack_connector.name
      assert_equal "ln", fresh.linear_connector.name
    end
    assert_equal 0, after.size
  end

  test "GET params populate request.query_parameters, const route options skip .id, helper delegates route, and unmatched returns 404" do
    board = Board.create!(name: "Dev")
    get board_page_path(board, mostrar: PageConfig::PAGE_SIZE)
    assert_response :success
    assert_equal "25", response.parsed_body["mostrar"]
    assert_equal [ "mostrar" ], response.parsed_body["qp_keys"]
    assert_equal "/boards/#{board.id}/page", response.parsed_body["helper_path"]

    get "/boards/#{board.id}/page", params: { mostrar: 100 }
    assert_response :success
    assert_equal "100", response.parsed_body["mostrar"]
    assert_equal [ "mostrar" ], response.parsed_body["qp_keys"]

    post "/gone_route", params: { a: 1 }
    assert_response :not_found
  end

  test "UPDATE quoting, pluck SQL format, sql.active_record binds, ActiveStorage service upload/stub, and Date.tomorrow/yesterday" do
    board = Board.create!(name: "B")
    c1 = board.cards.create!(body: "One")
    c2 = board.cards.create!(body: "Two")
    c1.comments.create!(body: "Hello")
    c2.comments.create!(body: "World")

    touch_sqls = collect_sqls { c1.touch }
    assert touch_sqls.any? { |p| p[:sql].start_with?('UPDATE "cards" SET "updated_at"') }, touch_sqls.map { |p| p[:sql] }.inspect

    pluck_sqls = collect_sqls do
      rows = Comment.where(card_id: [ c1.id, c2.id ]).order(:id).pluck(:card_id, :body)
      assert_equal [ [ c1.id, "Hello" ], [ c2.id, "World" ] ], rows
    end
    p0 = pluck_sqls.first
    assert_match(/SELECT "comments"\."card_id", "comments"\."body"/, p0[:sql])
    assert_equal [ c1.id, c2.id ].sort, p0[:binds].map(&:value).grep(Integer).sort

    uploaded_keys = []
    sub = ActiveSupport::Notifications.subscribe("service_upload.active_storage") { |*, payload| uploaded_keys << payload[:key] }
    begin
      blob = ActiveStorage::Blob.create_and_upload!(io: StringIO.new("abc"), filename: "a.txt", content_type: "text/plain")
      assert_equal [ blob.key ], uploaded_keys
      assert ActiveStorage::Blob.service.exist?(blob.key)
      blob.purge
      refute ActiveStorage::Blob.service.exist?(blob.key)
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end

    seen_stub = []
    stub_upload = ->(key, io, **) { seen_stub << [ key, io.read ] }
    ActiveStorage::Blob.service.stub(:upload, stub_upload) do
      ActiveStorage::Blob.create_and_upload!(io: StringIO.new("xyz"), filename: "b.txt", content_type: "text/plain")
    end
    assert_equal 1, seen_stub.size
    assert_equal "xyz", seen_stub.first[1]

    assert_equal Date.current + 1, Date.tomorrow
    assert_equal Date.current - 1, Date.yesterday
  end
end
"##,
        )
        .run_tests(&["test/models/wave15_test.rb"]);

    run.assert_passes();
}
