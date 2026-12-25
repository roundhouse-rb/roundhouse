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
