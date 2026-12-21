//! Regression tests for Wave 13 CRuby fixes:
//! 1. `belongs_to ..., autosave: true` (including `validate: false`) saves a
//!    loaded changed parent on `before_save`.
//! 2. Scoped `has_one` / `has_many` with explicit `inverse_of:` seats the
//!    owner on loaded records.
//! 3. Included model concerns overriding a synthesized column accessor and
//!    calling `super` sit ahead of `GeneratedAttributeMethods` in the MRO.
//! 4. `Relation#pluck` / `Relation#pick` decode `t.json` columns via
//!    `RoundhouseJsonColumn.load`.
//! 5. `ActiveSupport::CurrentAttributes` auto-resets after integration
//!    requests and around each test.
//! 6. `ActiveStorage::Blob#purge` deletes the DB row before service bytes and
//!    rescues `ActiveRecord::InvalidForeignKey` when still referenced.
//! 7. `Gemfile.lock` pinning `turbo-rails >= 2.0.21` switches
//!    `capture_turbo_stream_broadcasts` with a block to delta capture.
//! 8. `assert_difference` / `assert_no_difference` return the block's value
//!    when used in value position.
//! 9. `Params#merge` combines permitted params with an extra hash (works for
//!    both record-form and values-form `Params` classes).
//! 10. Trailing positional query hash on a `(.:format)` route helper inside
//!     `redirect_to` (`redirect_to article_path(@article, request.query_parameters)`)
//!     renders the query string via `RouteHelpers.query_suffix`.
//! 11. CRuby migration tests (`require Rails.root.join("db/migrate/...")`)
//!     with `ActiveRecord::Migration[8.1]`, `Connection#add_column`/
//!     `remove_column`, dynamic runtime `ActiveRecord::Base` subclasses
//!     (`table_name=`, `reset_column_information`), and `Base#values_at`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA_WITH_JSON_AND_BLOB: &str = r##"ActiveRecord::Schema[8.1].define(version: 2026_11_20_000001) do
  create_table "articles", force: :cascade do |t|
    t.string "title", null: false
    t.text "body", null: false
    t.json "metadata"
    t.boolean "featured", default: false, null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "comments", force: :cascade do |t|
    t.integer "article_id", null: false
    t.string "commenter"
    t.text "body", null: false
    t.integer "replica", default: 1, null: false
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

  create_table "active_storage_variant_records", force: :cascade do |t|
    t.bigint "blob_id", null: false
    t.string "variation_digest", null: false
  end

  add_foreign_key "active_storage_attachments", "active_storage_blobs", column: "blob_id"
  add_foreign_key "active_storage_variant_records", "active_storage_blobs", column: "blob_id"
end
"##;

const CURRENT_MODEL: &str = r##"class Current < ActiveSupport::CurrentAttributes
  attribute :actor_kind
end
"##;

const TITLE_TRACKER_CONCERN: &str = r##"module TitleTracker
  extend ActiveSupport::Concern

  def title=(value)
    @title_assigned = true
    super
  end

  def title_assigned?
    !!@title_assigned
  end
end
"##;

const ARTICLE_MODEL: &str = r##"class Article < ApplicationRecord
  include TitleTracker
  has_many :comments, dependent: :destroy
  has_one :primary_comment, -> { where(replica: 1) }, class_name: "Comment", inverse_of: :article
  validates :title, presence: true
end
"##;

const COMMENT_MODEL: &str = r##"class Comment < ApplicationRecord
  belongs_to :article, inverse_of: :primary_comment, autosave: true, validate: false

  def article_title=(val)
    article.title = val
  end
end
"##;

const WAVE13_CONTROLLER: &str = r##"class Wave13Controller < ApplicationController
  def set_actor
    Current.actor_kind = "agent"
    render plain: Current.actor_kind
  end

  def read_actor
    render plain: Current.actor_kind.to_s
  end

  def create_merged
    attrs = merged_params
    attrs.delete(:unused)
    article = Article.new(attrs.merge(extra_origin))
    article.save!
    render plain: "#{article.title}|#{article.body}"
  end

  def create_literal_merged
    article = Article.create!(literal_merged_params)
    render plain: "#{article.title}|#{article.body}"
  end

  def bounce
    article = Article.find(params[:id])
    redirect_to article_path(article, request.query_parameters)
  end

  private

  def merged_params
    params.require(:article).permit(:title, :unused)
  end

  def literal_merged_params
    params.require(:article).permit(:title).merge({ body: "from_literal" })
  end

  def extra_origin
    { body: "from_origin" }
  end
end
"##;

const GEMFILE_LOCK_TURBO_2_0_23: &str = r##"GEM
  remote: https://rubygems.org/
  specs:
    rails (8.1.3.1)
    turbo-rails (2.0.23)

PLATFORMS
  ruby

DEPENDENCIES
  rails
  turbo-rails
"##;

const MIGRATION_FILE: &str = r##"class BackfillArticleNotes < ActiveRecord::Migration[8.1]
  disable_ddl_transaction!

  class MigrationArticle < ActiveRecord::Base
    self.table_name = "articles"
  end

  def up
    MigrationArticle.reset_column_information
    if column_exists?(:articles, :note)
      MigrationArticle.where.not(note: nil).find_each do |article|
        say "migrating #{article.title}: #{article.note}"
        article.update_columns(title: "#{article.title} (#{article.note})")
      end
    end
    fresh = MigrationArticle.new(title: "FromMigration", body: "body", metadata: { "source" => "migration" }, featured: true)
    fresh.save!
  end

  def down
  end
end
"##;

const TEST_HELPER_SRC: &str = r##"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

class ActiveSupport::TestCase
end
"##;

const WAVE13_INTEGRATION_TEST: &str = r##"require "test_helper"
require Rails.root.join("db/migrate/20261120000002_backfill_article_notes")

class Wave13Test < ActionDispatch::IntegrationTest
  test "1. CurrentAttributes resets after request and does not leak to next test" do
    get "/wave13/set_actor"
    assert_response :success
    assert_equal "agent", response.body
    assert_nil Current.actor_kind
  end

  test "2. CurrentAttributes starts clean in subsequent test" do
    assert_nil Current.actor_kind
    get "/wave13/read_actor"
    assert_equal "", response.body
  end

  test "3. belongs_to autosave validate false, scoped has_one inverse_of, concern super, json pick/pluck" do
    article = Article.create!(title: "Initial", body: "Body", metadata: { "hits" => 3 }, featured: true)
    assert article.title_assigned?

    # JSON pick & pluck decode stored JSON string into Hash
    picked = Article.where(id: article.id).pick(:metadata)
    assert_equal({ "hits" => 3 }, picked)
    plucked = Article.where(id: article.id).pluck(:metadata)
    assert_equal([{ "hits" => 3 }], plucked)

    # Scoped has_one with explicit inverse_of seats article on primary_comment
    comment = Comment.create!(article: article, body: "Hi", replica: 1)
    loaded = article.primary_comment
    assert_equal comment.id, loaded.id
    assert_same article, loaded.article

    # belongs_to autosave: true, validate: false saves mutated loaded parent (even blank title!)
    comment = Comment.find(comment.id)
    comment.article_title = ""
    comment.save!
    assert_equal "", Article.find(article.id).title

    # values_at on compiled ActiveRecord::Base model
    assert_equal ["", "Body", true], Article.find(article.id).values_at(:title, :body, :featured)
  end

  test "4. assert_difference and assert_no_difference return block value" do
    Article.create!(title: "Keep", body: "Body")
    v1 = assert_no_difference("Article.count") do
      "kept-value"
    end
    assert_equal "kept-value", v1

    created = assert_difference("Article.count", 1) do
      Article.create!(title: "Added", body: "Body")
    end
    assert_equal "Added", created.title
  end

  test "5. Params#merge and redirect_to route helper with trailing query hash" do
    post "/wave13/create_merged", params: { article: { title: "Merged", unused: "x" } }
    assert_response :success
    assert_equal "Merged|from_origin", response.body

    post "/wave13/create_literal_merged", params: { article: { title: "LiteralMerged" } }
    assert_response :success
    assert_equal "LiteralMerged|from_literal", response.body

    article = Article.last
    get "/wave13/bounce/#{article.id}?tab=notes&q=hi"
    assert_response :redirect
    assert_includes response.location, "/articles/#{article.id}?"
    assert_includes response.location, "tab=notes"
    assert_includes response.location, "q=hi"
  end

  test "6. turbo-rails 2.0.23 capture_turbo_stream_broadcasts captures delta" do
    assert_equal true, Rails.application.config_turbo_broadcast_delta
    article = Article.create!(title: "Stream", body: "Body")
    Turbo::StreamsChannel.broadcast_refresh_to(article)

    before_delta = capture_turbo_stream_broadcasts(article) do
      # emit nothing during the block
    end
    assert_equal 0, before_delta.length

    during_delta = capture_turbo_stream_broadcasts(article) do
      Turbo::StreamsChannel.broadcast_refresh_to(article)
    end
    assert_equal 1, during_delta.length
  end

  test "7. migration test with add_column, remove_column, say, dynamic MigrationArticle" do
    article = Article.create!(title: "Alpha", body: "Body")
    conn = ActiveRecord::Base.connection
    conn.add_column :articles, :note, :string
    begin
      conn.exec_update("UPDATE articles SET note = ? WHERE id = ?", "articles", ["v2", article.id])
      out = StringIO.new
      prev = $stdout
      $stdout = out
      begin
        BackfillArticleNotes.new.migrate(:up)
      ensure
        $stdout = prev
      end
      assert_match(/migrating Alpha: v2/, out.string)
      assert_equal "Alpha (v2)", article.reload.title
      migrated = Article.find_by!(title: "FromMigration")
      assert_equal({ "source" => "migration" }, migrated.metadata)
      assert_equal true, migrated.featured
    ensure
      conn.remove_column :articles, :note
      BackfillArticleNotes::MigrationArticle.reset_column_information
    end
  end

  test "8. ActiveStorage::Blob#purge rescues InvalidForeignKey and preserves file when still referenced" do
    blob = ActiveStorage::Blob.create_and_upload!(io: StringIO.new("hello"), filename: "a.txt", content_type: "text/plain")
    conn = ActiveRecord::Base.connection
    conn.exec_insert(
      "INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at) VALUES (?, ?, ?, ?, ?)",
      "attach",
      ["file", "Article", 1, blob.id, Time.now.utc.strftime("%Y-%m-%d %H:%M:%S")]
    )
    # Still referenced: purge rescues InvalidForeignKey and leaves row + file intact
    blob.purge
    assert_equal "hello", blob.download
    assert_not_nil ActiveStorage::Blob.find_by(id: blob.id)

    # Remove reference: purge deletes DB row and file
    conn.exec_delete("DELETE FROM active_storage_attachments WHERE blob_id = ?", "detach", [blob.id])
    blob.purge
    assert_nil ActiveStorage::Blob.find_by(id: blob.id)
  end
end
"##;

#[test]
fn wave13_all_eleven_fixes_end_to_end() {
    let run = emit_and_run::real_blog()
        .write("db/schema.rb", SCHEMA_WITH_JSON_AND_BLOB)
        .write("Gemfile.lock", GEMFILE_LOCK_TURBO_2_0_23)
        .write("app/models/current.rb", CURRENT_MODEL)
        .write("app/models/concerns/title_tracker.rb", TITLE_TRACKER_CONCERN)
        .write("app/models/article.rb", ARTICLE_MODEL)
        .write("app/models/comment.rb", COMMENT_MODEL)
        .write("app/controllers/wave13_controller.rb", WAVE13_CONTROLLER)
        .write("db/migrate/20261120000002_backfill_article_notes.rb", MIGRATION_FILE)
        .write("test/test_helper.rb", TEST_HELPER_SRC)
        .write("test/models/wave13_test.rb", WAVE13_INTEGRATION_TEST)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave13/set_actor\", to: \"wave13#set_actor\"\n  get \"/wave13/read_actor\", to: \"wave13#read_actor\"\n  post \"/wave13/create_merged\", to: \"wave13#create_merged\"\n  post \"/wave13/create_literal_merged\", to: \"wave13#create_literal_merged\"\n  get \"/wave13/bounce/:id\", to: \"wave13#bounce\"\n",
        )
        .run_test("test/models/wave13_test.rb");

    run.assert_passes();
}
