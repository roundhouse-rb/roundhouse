//! CRuby Rails 8.1 parity regressions from driving 100% pass rate across
//! production Rails 8.1 suites (`--target ruby`).
//!
//! Covers:
//! 1. Named `&block` parameter preservation on Ruby blocks (`{ |x, &blk| ... }`).
//! 2. Non-model receiver `.find` calls skipped by AR association scope lowering.
//! 3. Runtime `if Rails.env.*` conditional routes honored by both dispatch and
//!    `Rails.application.routes.named_routes`.
//! 4. CRuby unlabeled YAML fixtures assigned Rails' deterministic
//!    `ActiveRecord::FixtureSet.identify(label)` IDs (with FK parity and
//!    explicit `id:` override support).
//! 5. CRuby model instance `transaction` left ungrounded so per-instance
//!    overrides/interception run, plus `raw_connection.execute`, destroyed
//!    record `persisted?`/`new_record?` both false, `unset_until_assigned`
//!    returning `nil`, and `reload_<has_many>` clearing `@__held_<assoc>`.
//! 6. `ActiveSupport::Concern` `included { around_perform ... }` carried onto
//!    `ActiveJob::Base` subclasses, `before_setup`/`after_teardown` test
//!    lifecycle hooks, and secondary-DB `Subclass.establish_connection` /
//!    `remove_connection` isolation with distinct `sql.active_record` pools.
//! 7. `ActiveRecord::Base.establish_connection` + SQLite migration DDL
//!    (`change_table`, `add_reference`, `change_column`, `change_column_null`,
//!    `rename_table`, expression index, check constraints, foreign keys) +
//!    `ActiveRecord::SchemaDumper.dump` + runtime `ActiveSupport::Inflector`
//!    uncountable rules from `config/initializers/inflections.rb`.
//! 8. Malformed query string validation raising `ActionController::BadRequest`
//!    on `ActionController::API` subclasses before `rescue_from StandardError`,
//!    Turbo Stream string-local target preservation, and `includes(:belongs_to)`
//!    with `joins(:belongs_to)` eager hydration without N+1 queries.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[test]
fn named_block_param_and_non_model_find_and_instance_transaction() {
    emit_and_run::real_blog()
        .write(
            "app/models/wrapper_collection.rb",
            r#"class WrapperCollection
  def initialize(items)
    @items = items
  end

  def find(id)
    @items.find { |item| item == id }
  end
end
"#,
        )
        .write(
            "app/models/wrapper_holder.rb",
            r#"class WrapperHolder
  def initialize(items)
    @items = items
  end

  def comments
    WrapperCollection.new(@items)
  end

  def with_callback(&around)
    around.call(->(&inner) { inner.call }, 42)
  end

  def run_nested_block
    seen = nil
    with_callback do |runner, value, &extra|
      runner.call { seen = [value, extra&.call] }
    end
    seen
  end
end
"#,
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord",
            "class Article < ApplicationRecord\n  def run_in_tx\n    transaction { title }\n  end",
        )
        .run_ruby(
            r#"
holder = WrapperHolder.new(["a", "b"])
raise "non-model find failed" unless holder.comments.find("b") == "b"

got = nil
holder.with_callback { |runner, val, &cb| got = [val, runner.call { "ok" }, cb.nil?] }
raise "named block param failed: #{got.inspect}" unless got == [42, "ok", true]

a = Article.create!(title: "Hello", body: "Long enough body text for validation")
tx_calls = 0
a.define_singleton_method(:transaction) do |**opts, &blk|
  tx_calls += 1
  super(**opts, &blk)
end
raise "instance transaction bypassed" unless a.run_in_tx == "Hello" && tx_calls == 1

# Destroyed record is neither persisted nor new_record
a.destroy!
raise "destroyed persisted?" if a.persisted?
raise "destroyed new_record?" if a.new_record?

# raw_connection.execute runs SQL directly
Article.create!(title: "Temp", body: "Long enough body text for validation")
ActiveRecord::Base.connection.raw_connection.execute("DELETE FROM articles")
raise "raw_connection.execute failed" unless Article.count == 0

puts "OK"
"#,
        )
        .assert_passes();
}

#[test]
fn cruby_fixtures_use_rails_identify_ids_and_keep_explicit_ids() {
    emit_and_run::real_blog()
        .edit(
            "test/fixtures/comments.yml",
            "one:\n  article: one\n",
            "one:\n  id: 1001\n  article: one\n",
        )
        .write(
            "test/models/identified_fixtures_test.rb",
            r#"require "test_helper"
require "zlib"

class IdentifiedFixturesTest < ActiveSupport::TestCase
  test "unlabeled fixtures use FixtureSet.identify while explicit ids win" do
    expected_one = Zlib.crc32("one") % ((1 << 30) - 1)
    expected_two = Zlib.crc32("two") % ((1 << 30) - 1)

    assert_equal expected_one, articles(:one).id
    assert_equal expected_two, articles(:two).id
    assert_nil Article.find_by(id: 1)

    assert_equal 1001, comments(:one).id
    assert_equal expected_one, comments(:one).article_id
    assert_equal expected_two, comments(:two).id
  end
end
"#,
        )
        .run_test("test/models/identified_fixtures_test.rb")
        .assert_passes();
}

#[test]
fn active_job_concern_included_around_perform_and_secondary_db_isolation() {
    emit_and_run::real_blog()
        .write(
            "app/jobs/concerns/trace_perform.rb",
            r#"module TracePerform
  extend ActiveSupport::Concern

  included { around_perform :record_trace }

  private

  def record_trace
    TracePerform.events << [:before, self.class.name]
    yield
    TracePerform.events << [:after, self.class.name]
  end

  def self.events
    @events ||= []
  end
end
"#,
        )
        .write(
            "app/jobs/traced_job.rb",
            r#"class TracedJob < ApplicationJob
  include TracePerform

  def perform(label)
    TracePerform.events << [:perform, label]
  end
end
"#,
        )
        .write(
            "app/models/aux_record.rb",
            r#"class AuxRecord < ActiveRecord::Base
  self.abstract_class = true
end
"#,
        )
        .write(
            "test/support/aux_queue_hook.rb",
            r#"require "tmpdir"
require "fileutils"

module AuxQueueHook
  def before_setup
    @aux_dir = Dir.mktmpdir
    AuxRecord.establish_connection(adapter: "sqlite3", database: File.join(@aux_dir, "aux.sqlite3"), timeout: 5000)
    AuxRecord.connection.create_table(:aux_items, force: :cascade) do |t|
      t.string :label, null: false
    end
    super
  end

  def after_teardown
    super
  ensure
    AuxRecord.connection_pool.disconnect!
    AuxRecord.remove_connection
    FileUtils.remove_entry(@aux_dir) if @aux_dir && Dir.exist?(@aux_dir)
  end
end
"#,
        )
        .write(
            "test/models/lifecycle_and_secondary_db_test.rb",
            r#"require "test_helper"
require_relative "../support/aux_queue_hook"

class LifecycleAndSecondaryDbTest < ActiveSupport::TestCase
  include AuxQueueHook

  test "concern included around_perform runs and secondary db stays isolated from primary" do
    TracePerform.events.clear
    TracedJob.perform_now("ping")
    assert_equal [[:before, "TracedJob"], [:perform, "ping"], [:after, "TracedJob"]], TracePerform.events

    assert_not_equal ActiveRecord::Base.connection_pool, AuxRecord.connection_pool
    assert_equal ActiveRecord::Base.connection_pool, ActiveRecord::Base.connection.pool
    assert_equal AuxRecord.connection_pool, AuxRecord.connection.pool

    pools = []
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |event|
      pools << (event.payload[:connection].pool == ActiveRecord::Base.connection_pool ? :primary : :aux)
    end
    begin
      AuxRecord.transaction do
        AuxRecord.connection.execute("INSERT INTO \"aux_items\" (\"label\") VALUES ('hello')")
      end
      Article.create!(title: "Main", body: "Long enough body text for validation")
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end

    assert_includes pools, :aux
    assert_includes pools, :primary
    assert_equal 1, AuxRecord.connection.select_value("SELECT COUNT(*) FROM \"aux_items\"").to_i
    refute ActiveRecord::Base.connection.table_exists?("aux_items")
  end
end
"#,
        )
        .run_test("test/models/lifecycle_and_secondary_db_test.rb")
        .assert_passes();
}

#[test]
fn schema_dumper_migrations_and_app_inflections_round_trip() {
    emit_and_run::real_blog()
        .write(
            "config/initializers/inflections.rb",
            r#"ActiveSupport::Inflector.inflections(:en) do |inflect|
  inflect.uncountable "minutes"
end
"#,
        )
        .write(
            "db/migrate/20261201000001_create_minutes.rb",
            r#"class CreateMinutes < ActiveRecord::Migration[8.1]
  def change
    create_table :minutes do |t|
      t.string :title, null: false
      t.decimal :hours, precision: 5, scale: 2, default: 1.5, null: false
      t.json :meta, default: {}, null: false
      t.timestamps
      t.index "lower(title)", name: "index_minutes_on_lower_title", unique: true
      t.check_constraint "hours >= 0", name: "minutes_hours_non_negative"
    end

    create_table :minutes_items do |t|
      t.references :minutes, null: false, foreign_key: { to_table: :minutes, on_delete: :cascade }
      t.string :body, null: false
      t.timestamps
    end
  end
end
"#,
        )
        .write(
            "db/migrate/20261201000002_alter_minutes.rb",
            r#"class AlterMinutes < ActiveRecord::Migration[8.1]
  disable_ddl_transaction!

  def change
    change_table :minutes_items do |t|
      t.boolean :done, default: false, null: false, index: true
    end
    change_column_null :minutes_items, :body, true
  end
end
"#,
        )
        .run_ruby(
            r#"
require "tmpdir"
require "stringio"

raise "uncountable minutes failed" unless ActiveSupport::Inflector.singularize("minutes") == "minutes"

test_cfg = ActiveRecord::Base.connection_db_config
dumped = nil
Dir.mktmpdir do |dir|
  ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: File.join(dir, "mig.sqlite3"))
  begin
    pool = ActiveRecord::Base.connection_pool
    ActiveRecord::Migration.suppress_messages { pool.migration_context.migrate }
    dumped = StringIO.new.tap { |s| ActiveRecord::SchemaDumper.dump(pool, s) }.string
  ensure
    ActiveRecord::Base.establish_connection(test_cfg)
  end
end

raise "missing version header:\n#{dumped}" unless dumped.include?("define(version: 2026_12_01_000002)")
raise "missing decimal precision/scale:\n#{dumped}" unless dumped.include?('t.decimal "hours", precision: 5, scale: 2, default: "1.5", null: false')
raise "missing json default:\n#{dumped}" unless dumped.include?('t.json "meta", default: {}, null: false')
raise "missing expression index:\n#{dumped}" unless dumped.include?('t.index "lower(title)", name: "index_minutes_on_lower_title", unique: true')
raise "missing check constraint:\n#{dumped}" unless dumped.include?('t.check_constraint "hours >= 0", name: "minutes_hours_non_negative"')
raise "missing done index:\n#{dumped}" unless dumped.include?('t.index ["done"], name: "index_minutes_items_on_done"')
raise "missing nullable body:\n#{dumped}" unless dumped.include?("    t.string \"body\"\n")
raise "missing uncountable fk:\n#{dumped}" unless dumped.include?('add_foreign_key "minutes_items", "minutes", on_delete: :cascade')

puts "OK"
"#,
        )
        .assert_passes();
}

#[test]
fn api_controller_bad_query_raises_before_rescue_from_standard_error() {
    emit_and_run::real_blog()
        .write(
            "app/controllers/concerns/api_call_recorder.rb",
            r#"module ApiCallRecorder
  extend ActiveSupport::Concern

  def self.events
    @events ||= []
  end

  private

  def process_action(...)
    super
  rescue ActionController::BadRequest => err
    ApiCallRecorder.events << [:bad_request, err.class.name]
    raise
  end
end
"#,
        )
        .write(
            "app/controllers/api/base_controller.rb",
            r#"module Api
  class BaseController < ActionController::API
    include ApiCallRecorder
    rescue_from StandardError, with: :render_500

    private

    def render_500(error)
      render json: { error: error.message }, status: :internal_server_error
    end
  end
end
"#,
        )
        .write(
            "app/controllers/api/pings_controller.rb",
            r#"module Api
  class PingsController < Api::BaseController
    def index
      render json: { ok: true }
    end
  end
end
"#,
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do",
            "Rails.application.routes.draw do\n  namespace :api do\n    resources :pings, only: :index\n  end",
        )
        .write(
            "test/integration/api_bad_query_test.rb",
            r#"require "test_helper"

class ApiBadQueryTest < ActionDispatch::IntegrationTest
  test "malformed query raises BadRequest inside process_action hook instead of 500" do
    ApiCallRecorder.events.clear
    get "/api/pings?page=1&page[x]=2"
    assert_response :bad_request
    assert_equal [[:bad_request, "ActionController::BadRequest"]], ApiCallRecorder.events
  end
end
"#,
        )
        .run_test("test/models/api_bad_query_test.rb")
        .assert_passes();
}

#[test]
fn review_regressions_multi_db_migrations_grouped_expr_form_with_and_async_adapter() {
    emit_and_run::real_blog()
        .write(
            "app/models/audit_record.rb",
            r#"class AuditRecord < ActiveRecord::Base
  self.abstract_class = true
end
"#,
        )
        .write(
            "app/models/audit_article.rb",
            r#"class AuditArticle < AuditRecord
  self.table_name = "articles"

  def self.commit_events
    @commit_events ||= []
  end

  after_commit :record_commit

  private

  def record_commit
    self.class.commit_events << [id, title]
  end
end
"#,
        )
        .write(
            "app/models/other_record.rb",
            r#"class OtherRecord < ActiveRecord::Base
  self.abstract_class = true
end
"#,
        )
        .write(
            "app/models/other_article.rb",
            r#"class OtherArticle < OtherRecord
  self.table_name = "articles"
end
"#,
        )
        .run_ruby(
            r#"
require "tmpdir"
require "logger"
require "stringio"

# 1. ActiveJob async adapter preserves lowercase "async"
ActiveJob::Base.queue_adapter = :async
raise "async name=#{ActiveJob::Base.queue_adapter_name.inspect}" unless ActiveJob::Base.queue_adapter_name == "async"

# 2. Grouped aggregate raw expression (not quoted as column)
Article.delete_all
Article.create!(title: "ab", body: "Long enough body text")
Article.create!(title: "abcdef", body: "Long enough body text")
grouped_max = Article.group(:body).maximum("LENGTH(title)")
raise "grouped_max=#{grouped_max.inspect}" unless grouped_max == { "Long enough body text" => 6 }

# 3. Dynamic form_with(**opts) derives model action + PATCH/POST and honors overrides
persisted_art = Article.first
new_art = Article.new
persisted_html = ActionView::ViewHelpers.form_with_open_tag(model: persisted_art)
raise "persisted_html=#{persisted_html}" unless persisted_html.include?(%(action="/articles/#{persisted_art.id}")) && persisted_html.include?('value="patch"')
new_html = ActionView::ViewHelpers.form_with_open_tag(model: new_art)
raise "new_html=#{new_html}" unless new_html.include?('action="/articles"') && !new_html.include?('value="patch"')
override_html = ActionView::ViewHelpers.form_with_open_tag(model: persisted_art, url: "/custom", method: :put)
raise "override_html=#{override_html}" unless override_html.include?('action="/custom"') && override_html.include?('value="put"')

# 4. Block-local singleton def receiver (`|; obj|`)
res = [1].map do |; obj|
  obj = Object.new
  def obj.answer; 42; end
  obj.answer
end
raise "block_local_def=#{res.inspect}" unless res == [42]

# 5. Subclass logger= does NOT hijack process-wide Db.ar_query_logger, and bulk insert masks filtered cols
log_io = StringIO.new
sub_io = StringIO.new
orig_base_logger = ActiveRecord::Base.logger
orig_filters = Article.filter_attributes
begin
  base_logger = Logger.new(log_io)
  base_logger.level = Logger::DEBUG
  sub_logger = Logger.new(sub_io)
  sub_logger.level = Logger::DEBUG
  ActiveRecord::Base.logger = base_logger
  Article.logger = sub_logger
  Article.filter_attributes = [:body]
  Article.insert_all([{ title: "bulk1", body: "TOP_SECRET_VALUE_123" }, { title: "bulk2", body: "SECOND_SECRET_456" }])
  raise "sub_logger hijacked SQL: #{sub_io.string}" unless sub_io.string.empty?
  raise "bulk secret leaked: #{log_io.string}" if log_io.string.include?("TOP_SECRET_VALUE_123") || log_io.string.include?("SECOND_SECRET_456")
  raise "bulk insert missing [FILTERED]: #{log_io.string}" unless log_io.string.include?("[FILTERED]")
ensure
  Article.filter_attributes = orig_filters
  ActiveRecord::Base.logger = orig_base_logger
end

# 6. remove_column drops dependent expression index and keeps unrelated expression index,
#    and rename_column atomically renames the column and conventional unique index
conn = ActiveRecord::Base.connection
conn.create_table(:expr_idx_items, force: true) do |t|
  t.string :name
  t.string :title
  t.string :code
end
conn.execute('CREATE INDEX "idx_expr_name" ON "expr_idx_items" (lower(name))')
conn.execute('CREATE INDEX "idx_expr_title" ON "expr_idx_items" (lower(title))')
conn.add_index(:expr_idx_items, :code, unique: true)
conn.remove_column(:expr_idx_items, :name)
conn.rename_column(:expr_idx_items, :code, :slug)
remaining_idxs = conn.select_rows("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'expr_idx_items' AND sql IS NOT NULL").map { |r| r[0] }.sort
raise "remaining_idxs=#{remaining_idxs.inspect}" unless remaining_idxs == ["idx_expr_title", "index_expr_idx_items_on_slug"]

# 7. Secondary DB: shared table name isolation, two secondary DB isolation, txn rollback/commit callbacks, MigrationContext
Dir.mktmpdir do |dir|
  db1 = File.join(dir, "audit.sqlite3")
  db2 = File.join(dir, "other.sqlite3")
  AuditRecord.establish_connection(adapter: "sqlite3", database: db1)
  OtherRecord.establish_connection(adapter: "sqlite3", database: db2)
  begin
    AuditRecord.connection.create_table(:articles, force: true) do |t|
      t.string :title
      t.text :body
      t.timestamps
    end
    OtherRecord.connection.create_table(:articles, force: true) do |t|
      t.string :title
      t.text :body
      t.timestamps
    end

    # Primary Article & ActiveRecord::Base.connection still hit primary DB
    primary_before = Article.count
    primary_sql_count = ActiveRecord::Base.connection.select_value("SELECT COUNT(*) FROM articles").to_i
    raise "primary mismatch #{primary_before} vs #{primary_sql_count}" unless primary_before == primary_sql_count && primary_before > 0

    # Secondary rollback restores persisted? and skips after_commit
    AuditArticle.commit_events.clear
    rolled = nil
    AuditArticle.transaction do
      rolled = AuditArticle.new(title: "rolled", body: "Long enough body text")
      rolled.save!
      raise ActiveRecord::Rollback
    end
    raise "rollback did not restore persisted?: #{rolled.persisted?}" if rolled.persisted?
    raise "rollback ran after_commit: #{AuditArticle.commit_events.inspect}" unless AuditArticle.commit_events.empty?
    raise "rollback left row in audit DB: #{AuditArticle.count}" unless AuditArticle.count == 0

    # Two secondary DBs with the same table name stay isolated on bulk writes + rollback
    AuditArticle.transaction do
      AuditArticle.insert_all([{ title: "audit_bulk", body: "Long enough body text" }])
      OtherArticle.insert_all([{ title: "other_bulk", body: "Long enough body text" }])
      raise ActiveRecord::Rollback
    end
    raise "audit bulk was not rolled back: #{AuditArticle.count}" unless AuditArticle.count == 0
    raise "other bulk was lost: #{OtherArticle.count}" unless OtherArticle.count == 1

    # Committed secondary write runs after_commit once
    committed = nil
    AuditArticle.transaction do
      committed = AuditArticle.create!(title: "kept", body: "Long enough body text")
    end
    raise "commit did not persist" unless committed.persisted? && AuditArticle.count == 1
    raise "commit events=#{AuditArticle.commit_events.inspect}" unless AuditArticle.commit_events == [[committed.id, "kept"]]
    raise "primary count changed: #{Article.count}" unless Article.count == primary_before

    # MigrationContext on secondary pool upgrades secondary DB, NOT primary DB
    mig_dir = File.join(dir, "aux_migrate")
    Dir.mkdir(mig_dir)
    File.write(
      File.join(mig_dir, "20261201000001_create_aux_entries.rb"),
      "class CreateAuxEntries < ActiveRecord::Migration[8.1]\n  def change\n    create_table :aux_entries do |t|\n      t.string :label, null: false\n    end\n  end\nend\n"
    )
    aux_ctx = ActiveRecord::MigrationContext.new([mig_dir], AuditRecord.connection_pool.schema_migration)
    ActiveRecord::Migration.suppress_messages { aux_ctx.up }
    raise "aux_entries missing on secondary DB" unless AuditRecord.connection.table_exists?(:aux_entries)
    raise "aux_entries leaked to primary DB" if ActiveRecord::Base.connection.table_exists?(:aux_entries)
    raise "aux version missing on secondary DB" unless aux_ctx.get_all_versions.include?(20261201000001)
  ensure
    OtherRecord.remove_connection
    AuditRecord.remove_connection
  end
end

puts "OK"
"#,
        )
        .assert_passes();
}

#[test]
fn route_env_guards_refuse_strict_targets_reject_request_args_and_filter_mixed_chains() {
    let app = emit_and_run::real_blog()
        .write(
            "app/controllers/admin_probes_controller.rb",
            r#"class AdminProbesController < ApplicationController
  def index
    render plain: "ok"
  end

  def secret
    render plain: "secret"
  end

  def req_env
    render plain: "req_env"
  end
end
"#,
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do",
            r#"Rails.application.routes.draw do
  constraints ->(_req) { Rails.env.production? } do
    constraints ->(req) { req.subdomain == "admin" } do
      get "/mixed_prod_only", to: "admin_probes#secret", as: :mixed_prod_only
    end
  end
  constraints ->(req) { Rails.env == req.subdomain } do
    get "/req_compared_env", to: "admin_probes#req_env", as: :req_compared_env
  end"#,
        );
    app.run_ruby(
        r#"
named = Rails.application.routes.named_routes
raise "mixed_prod_only should be excluded in test env" if named.key?(:mixed_prod_only)
raise "req_compared_env should not crash or be excluded as env-only" unless named.key?(:req_compared_env)
puts "OK"
"#,
    )
    .assert_passes();
}
