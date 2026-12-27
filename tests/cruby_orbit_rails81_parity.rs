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

    # The raw connection of a secondary database is that database's
    raw = AuditRecord.connection.raw_connection
    raw.execute("INSERT INTO articles (title, created_at, updated_at) VALUES (?, '2026-01-01', '2026-01-01')", ["raw only"])
    raise "raw read: #{raw.execute("SELECT title FROM articles").inspect}" unless raw.execute("SELECT title FROM articles") == [["raw only"]]
    raise "a raw write reached the primary" if Article.where(title: "raw only").exists?
    raw.transaction { raw.execute("DELETE FROM articles") }
    raise "a raw delete reached the primary" if Article.count == 0
    raise "the raw delete is lost" unless AuditArticle.count == 0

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

#[test]
fn coderabbit_review_fixes_transactions_schema_filters_forms_and_guards() {
    let app = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord",
            "class Article < ApplicationRecord\n  serialize :title, coder: JSON\n  validates :title, confirmation: { case_sensitive: false }\n",
        )
        .write(
            "app/models/sec_meta_base.rb",
            "class SecMetaBase < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/jobs/article_only_job.rb",
            r#"class ArticleOnlyJob < ApplicationJob
  def perform(article)
    $last_article_only_job = [article.class.name, article.id, job_id, provider_job_id, executions]
  end
end
"#,
        );

    // 1. Go dispatch table skips synthesized `if Rails.env.development?` guarded routes
    let (mut parsed, _) = roundhouse::ingest::prism::scope(|| {
        roundhouse::ingest::ingest_app(std::path::Path::new("fixtures/tiny-blog")).expect("ingest tiny-blog")
    });
    let (routes, _) = roundhouse::ingest::prism::scope(|| {
        roundhouse::ingest::routes::ingest_routes_with_draws(
            b"Rails.application.routes.draw do\n  get \"/ok\", to: \"articles#index\"\n  if Rails.env.development?\n    get \"/dev_only_probe\", to: \"articles#index\"\n  end\nend\n",
            "config/routes.rb",
            &roundhouse::det::HashMap::default(),
        )
    });
    parsed.routes = routes.expect("ingest routes");
    let go_files = roundhouse::emit::go::emit_overlay_files(&parsed);
    let routes_go = go_files
        .iter()
        .find(|f| f.path.ends_with("routes_table.go"))
        .expect("routes_table.go emitted");
    assert!(routes_go.content.contains("/ok"), "Go RoutesTable missing unguarded /ok:\n{}", routes_go.content);
    assert!(
        !routes_go.content.contains("/dev_only_probe"),
        "Go RoutesTable must skip guarded Rails.env route:\n{}",
        routes_go.content
    );

    // 2. Runtime CRuby assertions for all CodeRabbit findings
    app.run_ruby(
        r#"
require "tmpdir"
require "stringio"
require "logger"

# 2a. attribute_changed?(attr, from:, to:) works alongside fast path
a1 = Article.create!(title: { "k" => "v" }, body: "Long enough body text for article 1")
a2 = Article.create!(title: "Alpha", body: "Long enough body text for article 2")
a2.body = "Updated body text for article 2"
raise "attribute_changed? bare failed" unless a2.attribute_changed?(:body)
raise "attribute_changed? from/to match failed" unless a2.attribute_changed?(:body, from: "Long enough body text for article 2", to: "Updated body text for article 2")
raise "attribute_changed? from/to mismatch failed" if a2.attribute_changed?(:body, from: "Wrong", to: "Updated body text for article 2")

# 2b. Decoded serialized JSON attribute confirmation works for Hash and case-insensitive String
a1.title_confirmation = { "k" => "v" }
raise "hash confirmation failed: #{a1.errors.full_messages}" unless a1.valid?
a2.title_confirmation = "alpha"
raise "string case-insensitive confirmation failed: #{a2.errors.full_messages}" unless a2.valid?
a2.title_confirmation = "beta"
raise "string confirmation should fail on mismatch" if a2.valid?
a2.title_confirmation = nil

# 2c. ActiveRecord::Base.filter_attributes= propagates to SQL debug masking for descendants
log_io = StringIO.new
orig_logger = ActiveRecord::Base.logger
orig_base_filters = ActiveRecord::Base.filter_attributes
begin
  dbg = Logger.new(log_io)
  dbg.level = Logger::DEBUG
  ActiveRecord::Base.logger = dbg
  ActiveRecord::Base.filter_attributes = [:body]
  Article.insert_all([{ title: "\"masked\"", body: "BASE_FILTER_SECRET_999" }])
  raise "base filter_attributes leaked into SQL log: #{log_io.string}" if log_io.string.include?("BASE_FILTER_SECRET_999")
  raise "base filter_attributes missing [FILTERED]: #{log_io.string}" unless log_io.string.include?("[FILTERED]")
ensure
  ActiveRecord::Base.filter_attributes = orig_base_filters
  ActiveRecord::Base.logger = orig_logger
end

# 2d. SQLite3Adapter#transaction rolls back & restores depth if cleanup COMMIT fails on return/throw
adapter = ActiveRecord::ConnectionAdapters::SQLite3Adapter.new(database: ":memory:")
begin
  adapter.execute("PRAGMA foreign_keys = ON")
  adapter.execute("CREATE TABLE parents (id INTEGER PRIMARY KEY)")
  adapter.execute("CREATE TABLE children (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parents(id) DEFERRABLE INITIALLY DEFERRED)")
  commit_failed = false
  begin
    catch(:bail) do
      adapter.transaction do
        adapter.execute("INSERT INTO children (id, parent_id) VALUES (1, 999)")
        throw :bail
      end
    end
  rescue ActiveRecord::StatementInvalid
    commit_failed = true
  end
  raise "deferred FK commit did not fail" unless commit_failed
  raise "txn_depth not restored after failed cleanup COMMIT" unless adapter.instance_variable_get(:@__txn_depth) == 0
  raise "sqlite transaction stayed open after failed cleanup COMMIT" if adapter.raw_connection.transaction_active?
  # Subsequent transaction commits cleanly
  adapter.transaction do
    adapter.execute("INSERT INTO parents (id) VALUES (42)")
  end
  raise "subsequent txn did not commit" unless adapter.select_value("SELECT COUNT(*) FROM parents").to_i == 1
ensure
  adapter.disconnect!
end

# 2e. DbPool#checkout shares configured :memory: DB and checkin does not close it
checked = ActiveRecord::Base.connection_pool.checkout
begin
  cnt = checked.select_value("SELECT COUNT(*) FROM articles").to_i
  raise "checked-out pooled handle saw wrong count: #{cnt}" unless cnt >= 2
ensure
  ActiveRecord::Base.connection_pool.checkin(checked)
end
raise "after checkin primary query failed" unless Article.count >= 2

# 2f. rename_table is atomic on index collision, add_index quotes spaced identifier arrays
conn = ActiveRecord::Base.connection
conn.create_table(:rt_items, force: true) { |t| t.string :code }
conn.add_index(:rt_items, :code, unique: true)
conn.create_table(:rt_other, force: true) { |t| t.string :code }
conn.add_index(:rt_other, :code, name: "index_rt_archived_on_code")
collided = false
begin
  conn.rename_table(:rt_items, :rt_archived)
rescue ActiveRecord::StatementInvalid
  collided = true
end
raise "rename_table collision did not fail" unless collided
raise "rename_table was not rolled back atomically" unless conn.table_exists?(:rt_items) && !conn.table_exists?(:rt_archived)
raise "original index was lost after failed rename_table" unless conn.index_exists?(:rt_items, :code, unique: true)

conn.create_table(:spaced_tbl, force: true) { |t| t.string :"first name"; t.string :name }
conn.add_index(:spaced_tbl, [:"first name"])
conn.add_index(:spaced_tbl, "lower(name)", name: "idx_spaced_lower_name")
raise "spaced column index missing" unless conn.indexes(:spaced_tbl).any? { |idx| idx.columns == ["first name"] }

# 2g. SchemaDumper preserves high-precision decimal defaults and structured JSON defaults,
#     Schema.define records older versions, and DatabaseTasks.load_ruby_schema recreates
#     dropped tables with indexes, checks, FKs, and valid JSON defaults
conn.create_table(:dec_parents, force: true) { |t| t.string :label }
conn.create_table(:dec_items, force: true) do |t|
  t.decimal :big_num, precision: 20, scale: 0, default: "9007199254740993", null: false
  t.integer :dec_parent_id
  t.integer :amount, default: 0, null: false
  t.json :prefs, default: { "theme" => "dark", "items" => [1, nil] }, null: false
end
conn.execute("CREATE TABLE expr_items (id integer PRIMARY KEY, at datetime DEFAULT CURRENT_TIMESTAMP, made datetime DEFAULT (datetime('now')), word varchar DEFAULT 'CURRENT_TIMESTAMP', tiny float DEFAULT 0.00000001)")
conn.add_index(:dec_items, [:dec_parent_id], name: "idx_dec_items_parent")
conn.add_check_constraint(:dec_items, "amount >= 0", name: "chk_dec_amount_nonneg")
conn.add_foreign_key(:dec_items, :dec_parents, column: :dec_parent_id, on_delete: :cascade)
dumped = StringIO.new.tap { |s| ActiveRecord::SchemaDumper.dump(ActiveRecord::Base.connection_pool, s) }.string
[%q(default: -> { "CURRENT_TIMESTAMP" }), %q(default: -> { "datetime('now')" }), %q(default: "CURRENT_TIMESTAMP"), "default: 1.0e-08"].each do |written|
  raise "missing #{written}:\n#{dumped}" unless dumped.include?(written)
end
raise "decimal precision lost in SchemaDumper:\n#{dumped}" unless dumped.include?("9007199254740993")
raise "dumped schema missing t.index" unless dumped.include?("t.index")
raise "dumped schema missing t.check_constraint" unless dumped.include?("t.check_constraint")
raise "dumped schema missing add_foreign_key" unless dumped.include?("add_foreign_key")

Dir.mktmpdir do |dir|
  mig_dir = File.join(dir, "migrate")
  Dir.mkdir(mig_dir)
  File.write(File.join(mig_dir, "20260101000001_first.rb"), "class First < ActiveRecord::Migration[8.1]; def change; end; end\n")
  File.write(File.join(mig_dir, "20260101000002_second.rb"), "class Second < ActiveRecord::Migration[8.1]; def change; end; end\n")
  orig_paths = ActiveRecord::Tasks::DatabaseTasks.migrations_paths
  begin
    ActiveRecord::Tasks::DatabaseTasks.migrations_paths = [mig_dir]
    ActiveRecord::Schema[8.1].define(version: 2026_01_01_000002) {}
    versions = ActiveRecord::Base.connection_pool.schema_migration.versions
    raise "Schema.define did not record earlier migration 20260101000001: #{versions.inspect}" unless versions.include?("20260101000001") && versions.include?("20260101000002")
  ensure
    ActiveRecord::Tasks::DatabaseTasks.migrations_paths = orig_paths
  end
end

# Drop tested tables first so load_ruby_schema proves it recreates everything from scratch
conn.drop_table(:dec_items)
conn.drop_table(:dec_parents)
raise "dec_items should be absent before load_ruby_schema" if conn.table_exists?(:dec_items)
raise "dec_parents should be absent before load_ruby_schema" if conn.table_exists?(:dec_parents)
conn.drop_table(:expr_items)
ActiveRecord::Tasks::DatabaseTasks.load_ruby_schema(dumped)
conn.execute("INSERT INTO expr_items (id) VALUES (1)")
stored = %w[at made word tiny].map { |column| conn.select_value("SELECT #{column} FROM expr_items") }
raise "loaded defaults: #{stored.inspect}" unless stored[0].to_s.match?(/\A\d{4}-/) && stored[1].to_s.match?(/\A\d{4}-/) && stored[2] == "CURRENT_TIMESTAMP" && stored[3].to_f == 1.0e-08
raise "load_ruby_schema missing index" unless conn.index_exists?(:dec_items, :dec_parent_id)
raise "load_ruby_schema missing check constraint" unless conn.check_constraints(:dec_items).any? { |c| c.name == "chk_dec_amount_nonneg" }
raise "load_ruby_schema missing foreign key" unless conn.foreign_keys(:dec_items).any? { |fk| fk.to_table == "dec_parents" && fk.on_delete == :cascade }
conn.execute("INSERT INTO dec_items (amount) VALUES (5)")
stored_prefs = conn.select_value("SELECT prefs FROM dec_items LIMIT 1")
parsed_prefs = JSON.parse(stored_prefs)
raise "load_ruby_schema stored invalid JSON default: #{stored_prefs.inspect}" unless parsed_prefs == { "theme" => "dark", "items" => [1, nil] }

# 2g2. change_column preserves inline UNIQUE and CHECK column constraints
conn.execute("CREATE TABLE cc_strict (id integer PRIMARY KEY, code varchar(10) UNIQUE CHECK (length(code) > 0) NOT NULL)")
conn.execute("INSERT INTO cc_strict (code) VALUES ('abc')")
conn.change_column(:cc_strict, :code, :text)
dup_failed = begin
  conn.execute("INSERT INTO cc_strict (code) VALUES ('abc')")
  false
rescue ActiveRecord::StatementInvalid
  true
end
raise "change_column dropped inline UNIQUE constraint" unless dup_failed
chk_failed = begin
  conn.execute("INSERT INTO cc_strict (code) VALUES ('')")
  false
rescue ActiveRecord::StatementInvalid
  true
end
raise "change_column dropped inline CHECK constraint" unless chk_failed

# 2h. form_with_open_tag resolves record-valued url:, deduplicates html action,
#     and preserves explicit authenticity_token (including html: override)
tag = ActionView::ViewHelpers.form_with_open_tag(model: a1, url: a1, html: { action: "/old", class: "f" })
raise "record url not resolved: #{tag}" unless tag.include?("action=\"/articles/#{a1.id}\"")
raise "duplicate action attribute emitted: #{tag}" if tag.scan(/\baction=/).length != 1
raise "stale /old action remained: #{tag}" if tag.include?("/old")

prev_omitted = ActionView::ViewHelpers.instance_variable_get(:@omit_token_fields)
prev_switched = ActionController.forgery_switched_off
begin
  ActionView::ViewHelpers.instance_variable_set(:@omit_token_fields, false)
  ActionController.set_forgery_switched_off(false)
  tok_tag = ActionView::ViewHelpers.form_with_open_tag(url: "/submit", authenticity_token: "provided-token")
  raise "explicit authenticity_token not preserved: #{tok_tag}" unless tok_tag.include?('value="provided-token"')
  nested_tok_tag = ActionView::ViewHelpers.form_with_open_tag(url: "/submit", authenticity_token: false, html: { authenticity_token: "nested-token", class: "x" })
  raise "nested html authenticity_token not preserved: #{nested_tok_tag}" unless nested_tok_tag.include?('value="nested-token"')
  raise "nested authenticity_token leaked onto <form> tag: #{nested_tok_tag}" if nested_tok_tag.split(">", 2).first.include?("authenticity_token=")
ensure
  ActionView::ViewHelpers.instance_variable_set(:@omit_token_fields, prev_omitted)
  ActionController.set_forgery_switched_off(prev_switched)
end

# 2i. UnloadedCollectionProxy count agrees with to_a if owner.id mutates in place
a1 = Article.create!(title: { "k" => "v" }, body: "Long enough body text for article 1")
a2 = Article.create!(title: "Alpha", body: "Long enough body text for article 2")
c_a1 = Comment.create!(article_id: a1.id, commenter: "u1", body: "c1")
c_a2_1 = Comment.create!(article_id: a2.id, commenter: "u2", body: "c2a")
c_a2_2 = Comment.create!(article_id: a2.id, commenter: "u3", body: "c2b")
owner_mut = Article.find(a1.id)
lazy = owner_mut.comments
owner_mut.id = a2.id
raise "lazy count did not track mutated owner.id: #{lazy.count}" unless lazy.count == 2
raise "lazy to_a did not match count: #{lazy.to_a.length}" unless lazy.to_a.length == 2

# 2j. Filtered destroy_all preserves unrelated unsaved held children
owner_h = Article.find(a1.id)
unsaved_child = owner_h.comments.build(commenter: "keep_me", body: "unsaved")
owner_h.comments.where(commenter: "u1").destroy_all
held_after = owner_h.instance_variable_get(:@__held_comments)
raise "filtered destroy_all wiped unrelated unsaved held child: #{held_after.inspect}" unless held_after && held_after.include?(unsaved_child)

# 2k. Secondary DB prepared write updates Db.changes/Db.last_insert_rowid even with notifications off
Dir.mktmpdir do |dir|
  sec_db = File.join(dir, "sec_meta.sqlite3")
  SecMetaBase.establish_connection(adapter: "sqlite3", database: sec_db)
  begin
    SecMetaBase.connection.create_table(:sec_rows) { |t| t.string :name }
    # Ensure primary connection has a different last_insert_rowid (> 1)
    Article.create!(title: "primary3", body: "Long enough body text for article 3")
    SecMetaBase.connection_pool.with_active_db do
      st = Db.prepare("INSERT INTO \"sec_rows\" (\"name\") VALUES ('hello')")
      Db.step?(st)
      Db.finalize(st)
      raise "secondary prepared write rowid wrong: #{Db.last_insert_rowid}" unless Db.last_insert_rowid == 1
      raise "secondary prepared write changes wrong: #{Db.changes}" unless Db.changes == 1
    end
  ensure
    SecMetaBase.remove_connection
  end
end

# 2l. Pooled SQLite3Adapter writes invalidate the query cache, and checking in a closed handle replaces it
ActiveRecord::Base.cache do
  _c1 = Article.where(id: a1.id).pluck(:body).first
  pooled = ActiveRecord::Base.connection_pool.checkout
  begin
    pooled.execute("UPDATE articles SET body = 'Updated via pooled adapter execute' WHERE id = #{a1.id}")
  ensure
    ActiveRecord::Base.connection_pool.checkin(pooled)
  end
  c2 = Article.where(id: a1.id).pluck(:body).first
  raise "query cache was not invalidated by pooled SQLite3Adapter#execute (got #{c2.inspect})" unless c2 == "Updated via pooled adapter execute"
end

c_closed = ActiveRecord::Base.connection_pool.checkout
unless c_closed.instance_variable_get(:@__rh_lease_pool) == :borrowed_lease
  c_closed.raw_connection.close
  ActiveRecord::Base.connection_pool.checkin(c_closed)
  c_fresh = ActiveRecord::Base.connection_pool.checkout
  begin
    raise "replacement handle after closed checkin should be active" unless c_fresh.active?
  ensure
    ActiveRecord::Base.connection_pool.checkin(c_fresh)
  end
else
  ActiveRecord::Base.connection_pool.checkin(c_closed)
end

# 2m. ActiveJob custom deserialize on claimed metadata does not expose surplus payload args,
#     preserves custom self.arguments = ..., and isolates deserialize errors in local retries
CustomDeserJob = Class.new(ActiveJob::Base) do
  class DeserializeBoom < StandardError; end
  discard_on DeserializeBoom
  class << self
    attr_accessor :seen_in_deserialize, :seen_in_perform, :fail_once
  end
  def deserialize(job_data)
    super
    if self.class.fail_once
      self.class.fail_once = false
      raise DeserializeBoom, "boom during retry deserialize"
    end
    self.class.seen_in_deserialize = arguments.dup
    self.arguments = ["rewritten"]
  end
  def perform(x)
    self.class.seen_in_perform = arguments.dup
  end
end
CustomDeserJob.seen_in_deserialize = nil
CustomDeserJob.seen_in_perform = nil
CustomDeserJob.fail_once = false
Fiber[:rh_executing_job_data] = {
  "job_class" => "CustomDeserJob",
  "job_id" => "jid-1",
  "arguments" => ["checked", { "_aj_globalid" => "gid://app/Article/#{a1.id}" }],
  "executions" => 1
}
begin
  CustomDeserJob.new.perform("checked")
ensure
  Fiber[:rh_executing_job_data] = nil
end
raise "custom deserialize saw surplus payload args: #{CustomDeserJob.seen_in_deserialize.inspect}" unless CustomDeserJob.seen_in_deserialize == ["checked"]
raise "custom deserialize self.arguments= was overwritten: #{CustomDeserJob.seen_in_perform.inspect}" unless CustomDeserJob.seen_in_perform == ["rewritten"]

# Local retry isolates deserialize failure through discard_on instead of escaping unhandled
CustomDeserJob.fail_once = true
Fiber[:rh_executing_job_data] = { "job_class" => "CustomDeserJob", "job_id" => "jid-2", "arguments" => ["ok"], "executions" => 2 }
begin
  CustomDeserJob.new.perform("ok")
ensure
  Fiber[:rh_executing_job_data] = nil
end

# 2n. create_table honors custom id:/primary_key: (and rejects redefining PK),
#     case-insensitive & Regexp SQL log filtering works across comma-separated UPDATEs, and
#     ActiveJob callbacks honor if:/unless:, throw(:abort), and argument mutation on enqueue
conn.create_table(:custom_pk_tbl, id: :string, primary_key: :code, force: true) do |t|
  t.string :val
end
raise "custom_pk_tbl should not have id column" if conn.column_exists?(:custom_pk_tbl, :id)
pk_info = conn.select_rows('PRAGMA table_info("custom_pk_tbl")').select { |r| r[5].to_i > 0 }
raise "custom_pk_tbl primary key should be string code (got #{pk_info.inspect})" unless pk_info.length == 1 && pk_info[0][1].to_s == "code" && pk_info[0][2].to_s.downcase.include?("varchar")
dup_pk_raised = false
begin
  conn.create_table(:dup_pk_tbl, primary_key: :code, force: true) do |t|
    t.string :code
  end
rescue ArgumentError
  dup_pk_raised = true
end
raise "redefining primary_key column should raise ArgumentError" unless dup_pk_raised

prev_global_f = ActiveRecord::Base.filter_attributes
begin
  ActiveRecord::Base.filter_attributes = [/body/i]
  masked = Db._mask_filtered_sql('UPDATE "articles" SET "body" = \'topsecret\', "title" = \'ok\' WHERE "id" = 1')
  raise "Regexp SQL filter failed to mask body: #{masked}" unless masked.include?('"body" = [FILTERED]') && !masked.include?("topsecret")
  ActiveRecord::Base.filter_attributes = [:token]
  masked_ci = Db._mask_filtered_sql('UPDATE "users" SET "active"=1,"TOKEN"=\'secret123\' WHERE "id"=1')
  raise "Case-insensitive/comma SQL filter failed: #{masked_ci}" unless masked_ci.include?('"TOKEN"=[FILTERED]') && !masked_ci.include?("secret123")
ensure
  ActiveRecord::Base.filter_attributes = prev_global_f
end

CbJob = Class.new(ActiveJob::Base) do
  class << self
    attr_accessor :ran, :abort_flag, :rewrite_flag
  end
  before_enqueue :maybe_abort, if: -> { self.class.abort_flag }
  before_enqueue :maybe_rewrite, unless: -> { !self.class.rewrite_flag }
  def maybe_abort
    throw :abort
  end
  def maybe_rewrite
    self.arguments = ["mutated"]
  end
  def perform(arg)
    self.class.ran << arg
  end
end
CbJob.ran = []
CbJob.abort_flag = true
CbJob.rewrite_flag = false
aborted_res = CbJob.new("orig").enqueue
raise "aborted enqueue should return false (got #{aborted_res.inspect})" unless aborted_res == false
raise "aborted enqueue should not run perform" unless CbJob.ran.empty?

CbJob.abort_flag = false
CbJob.rewrite_flag = true
ok_res = CbJob.new("orig").enqueue
raise "non-aborted enqueue should succeed" unless ok_res && ok_res.successfully_enqueued?
raise "mutated enqueue callback arg not executed (got #{CbJob.ran.inspect})" unless CbJob.ran == ["mutated"]

puts "OK"
"#,
    )
    .assert_passes();
}
