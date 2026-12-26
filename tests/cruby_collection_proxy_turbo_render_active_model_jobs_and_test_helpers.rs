//! End-to-end CRuby parity tests for:
//! - String template literals inside `respond_to { |format| format.turbo_stream { render "dir/name" } }`
//! - `CollectionProxy` SQL delegations (`pick`, `pluck`, `sum(Arel.sql(...))`, `excluding`, `without`, `sole`, `find_sole_by`, `maximum`, `minimum`)
//! - Tableless `ActiveModel::Model` synthesized `persisted? => false`
//! - Carried test support helpers preserving migration/gem requires, qualified constant heads, and inner-class parents
//! - `ActiveJob::Base` `limits_concurrency` replay and `concurrency_key` / `initialize(*args)`
//! - `Array#+` element union across distinct non-subclass classes
//! - `ActiveSupport::TimeZone#tzinfo` returning a real `TZInfo::Timezone` when `tzinfo` is available
//! - View helper module `t`/`l` delegation, `ActionController::Base.logger=`
//! - `ActionDispatch::Request#form_data?`, `ActionDispatch::Session#id` rotation on `reset_session`,
//!   `Rails.application.routes.named_routes`, `ActionDispatch::Routing::RouteSet#draw_paths=` / `#draw`,
//!   and `ActionDispatch::IntegrationTest#process`
//! - `ActiveRecord::Base.reflect_on_all_associations`, `Connection#indexes`, `add_check_constraint` / `remove_check_constraint`,
//!   `columns` type refinement, `connection_pool.migration_context`, and `ActiveRecord::DatabaseConfigurations.new`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"
ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "projects", force: :cascade do |t|
    t.string "name", null: false
    t.datetime "launched_at"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "entries", force: :cascade do |t|
    t.integer "project_id", null: false
    t.integer "minutes", default: 0, null: false
    t.string "label"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
    t.index ["project_id", "minutes"], name: "index_entries_on_project_id_and_minutes"
  end
end
"#;

const MIGRATION_RB: &str = r#"
class AddNotesToProjects < ActiveRecord::Migration[8.1]
  def change
    if table_exists?(:projects)
      add_column :projects, :notes, :string
      add_index :projects, :notes, name: "index_projects_on_notes"
    end
  end
end
"#;

const PROJECT_RB: &str = r#"
class Project < ApplicationRecord
  has_many :entries, dependent: :destroy
end
"#;

const OWNED_RECORD_RB: &str = r#"
class OwnedRecord < ApplicationRecord
  self.abstract_class = true
  belongs_to :project
end
"#;

const ENTRY_RB: &str = r#"
class Entry < OwnedRecord
end
"#;

const PERSISTED_CONCERN_RB: &str = r#"
module AlwaysPersisted
  def persisted?
    true
  end
end
"#;

const VIRTUAL_RECORD_RB: &str = r#"
class VirtualRecord
  include ActiveModel::Model
  include AlwaysPersisted

  attr_accessor :label
end
"#;

const ALIASED_PERSISTED_RECORD_RB: &str = r#"
class AliasedPersistedRecord
  include ActiveModel::Model
  include AlwaysPersisted

  def saved_locally?
    false
  end

  alias persisted? saved_locally?
end
"#;

const DRAFT_FORM_RB: &str = r#"
class DraftForm
  include ActiveModel::Model

  attr_accessor :title

  validates :title, presence: true
end
"#;

const UNASSIGNED_GROUP_RB: &str = r#"
class UnassignedGroup
  def initialize(label)
    @label = label
  end

  def name
    @label
  end

  def entries
    []
  end
end
"#;

const GROUP_LOOKUP_RB: &str = r#"
class GroupLookup
  def self.find_entries(target_name)
    groups = Project.order(:id).to_a + [UnassignedGroup.new("Unassigned")]
    chosen = groups.detect { |group| group.name == target_name }
    chosen ? chosen.entries : nil
  end
end
"#;

const THROTTLED_JOB_RB: &str = r##"
class ThrottledJob < ApplicationJob
  limits_concurrency to: 1, key: ->(record_id, mode: nil) { "#{record_id}:#{mode || :default}" }, duration: 120, on_conflict: :discard

  def perform(_record_id, mode: nil)
    mode
  end
end
"##;

const NOTICES_HELPER_RB: &str = r#"
module NoticesHelper
  def self.greeting_label
    t("notices.hello", name: "Ada")
  end
end
"#;

const LOCALE_EN_YML: &str = r#"
en:
  notices:
    hello: "Hello, %{name}"
"#;

const EXTRA_ROUTES_RB: &str = r#"
namespace :internal do
  resources :audits, only: [:index, :show]
end
"#;

const INFLECTIONS_RB: &str = r#"
ActiveSupport::Inflector.inflections(:en) do |inflect|
  inflect.acronym "API"
end
"#;

const API_KEYS_CONTROLLER_RB: &str = r#"
class APIKeysController < ApplicationController
  def index
    render plain: "keys"
  end
end
"#;

const ROUTES_RB: &str = r#"
Rails.application.routes.draw do
  resources :projects, only: [:index, :update] do
    member do
      patch :refresh
      patch :stream_plain
      get :nonliteral_formats
      get :fallback_format
      get :stream_locals
    end
  end
  get "/api_keys", to: "api_keys#index", as: :api_keys
  get "/raw/:id", to: "projects#index", as: :raw_project, format: false
  get "/admin_only", to: "projects#index", as: :admin_only, constraints: ->(req) { req.subdomain == "admin" }
  post "/sessions", to: "sessions#create", as: :sessions
  post "/sessions/ping", to: "sessions#ping", as: :ping_session
end
"#;

const PROJECTS_CONTROLLER_RB: &str = r##"
class ProjectsController < ApplicationController
  def index
    render plain: "ok"
  end

  def update
    @project = Project.find(params[:id])
    @was_form = request.form_data?
    respond_to do |format|
      format.turbo_stream { render "projects/updated" }
      format.html { render plain: "form=#{@was_form}" }
      format.json { render json: { form: @was_form } }
    end
  end

  def refresh
    @project = Project.find(params[:id])
    @was_form = request.form_data?
    respond_to do |format|
      format.turbo_stream { render "projects/updated", formats: [:turbo_stream] }
    end
  end

  def stream_plain
    respond_to do |format|
      format.turbo_stream { render plain: "<turbo-stream action=\"remove\" target=\"x\"></turbo-stream>", formats: [:turbo_stream] }
    end
  end

  def nonliteral_formats
    @attempted = false
    render :show, formats: [:html, mark_format_attempt]
  end

  def fallback_format
    @attempted = false
    render :show, formats: [:js, :html]
  end

  def stream_locals
    render :show, formats: [:turbo_stream], locals: { slug: "secret-42" }
  end

  private

  def mark_format_attempt
    @attempted = true
    response.set_header("X-Format-Attempt", "1")
    :text
  end
end
"##;

const SESSIONS_CONTROLLER_RB: &str = r#"
class SessionsController < ApplicationController
  def create
    reset_session
    session[:actor] = "signed-in"
    render plain: session.id.to_s
  end

  def ping
    session[:seen] = true
    render plain: session.id.to_s
  end
end
"#;

const UPDATED_TURBO_STREAM_ERB: &str = r#"<turbo-stream action="replace" target="project_<%= @project.id %>"><template>Updated <%= @project.name %> (<%= @was_form %>)</template></turbo-stream>"#;

const SHOW_HTML_ERB: &str = r#"<div>shown:<%= @attempted %></div>"#;

const SHOW_TURBO_STREAM_ERB: &str = r#"<turbo-stream action="update" target="slug_box"><template><%= slug %></template></turbo-stream>"#;

const FAKE_GATEWAY_HELPER_RB: &str = r#"
require Rails.root.join("db/migrate/20260102000001_add_notes_to_projects")

class FakeGateway
  class Clock
    def self.now_label
      "tick-42"
    end
  end

  def migration_loaded?
    defined?(AddNotesToProjects) ? true : false
  end
end
"#;

const TEST_HELPER_RB: &str = r#"
ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

class ActiveSupport::TestCase
  parallelize(workers: 1)
end
"#;

const PARITY_TEST_RB: &str = r##"
require "test_helper"

class WriteSqlMigration < ActiveRecord::Migration
  def change
    update("UPDATE counters SET n = n + 1 WHERE id = 1")
  end
end

class ReplaceParentMigration < ActiveRecord::Migration
  def change
    execute("DELETE FROM fk_parents WHERE id = 1")
    execute("INSERT INTO fk_parents (id) VALUES (1)")
  end
end

class AddOwnerReferencesMigration < ActiveRecord::Migration
  def change
    add_reference(:ref_items, :owner, foreign_key: { on_delete: :cascade }, default: 7, null: false)
    add_belongs_to(:ref_items, :backup_owner, foreign_key: { to_table: :owners }, default: 7)
  end
end

class AddInvalidOwnerReferenceMigration < ActiveRecord::Migration
  def change
    add_reference(:ref_items, :broken_owner, foreign_key: { to_table: :owners }, default: 999)
  end
end

class CrubyParitySuiteTest < ActionDispatch::IntegrationTest
  class TimedGateway < FakeGateway
    def tick
      FakeGateway::Clock.now_label
    end
  end

  test "respond_to turbo_stream renders string template and tracks form_data?" do
    project = Project.create!(name: "Alpha")

    patch project_path(project), params: { project: { name: "Alpha" } }, as: :turbo_stream
    assert_response :success
    assert_includes response.body, "<turbo-stream"
    assert_includes response.body, "Updated Alpha (true)"

    patch refresh_project_path(project), params: { project: { name: "Alpha" } }, as: :turbo_stream
    assert_response :success
    assert_includes response.body, "<turbo-stream"
    assert_includes response.body, "Updated Alpha (true)"

    patch stream_plain_project_path(project), as: :turbo_stream
    assert_response :success
    assert_equal "text/vnd.turbo-stream.html", response.media_type
    assert_includes response.body, "<turbo-stream"

    get nonliteral_formats_project_path(project)
    assert_response :success
    assert_equal "1", response.headers["X-Format-Attempt"]
    assert_includes response.body, "shown:true"

    get fallback_format_project_path(project)
    assert_response :success
    assert_includes response.body, "shown:false"

    get stream_locals_project_path(project)
    assert_response :success
    assert_includes response.body, "<template>secret-42</template>"

    patch project_path(project), params: { project: { name: "Alpha" } }, as: :json
    assert_response :success
    assert_equal({ "form" => false }, JSON.parse(response.body))
  end

  test "CollectionProxy delegates pick, pluck, sum(Arel.sql), excluding, sole, min/max" do
    project = Project.create!(name: "Metrics")
    e1 = Entry.create!(project: project, minutes: 30, label: "first")
    e2 = Entry.create!(project: project, minutes: 90, label: "second")

    picked = project.entries.pick(Arel.sql("SUM(minutes)"), Arel.sql("COUNT(*)"))
    assert_equal [120, 2], picked

    doubled = project.entries.sum(Arel.sql("minutes * 2"))
    assert_equal 240.0, doubled

    assert_equal [30, 90], project.entries.pluck(:minutes).sort
    assert_equal 30, project.entries.minimum(:minutes)
    assert_equal 90, project.entries.maximum(:minutes)
    assert_equal [e2.id], project.entries.excluding(e1).pluck(:id)
    assert_equal [e1.id], project.entries.without(e2).pluck(:id)
    assert_equal e2.id, project.entries.find_sole_by(label: "second").id

    solo_project = Project.create!(name: "Solo")
    solo = Entry.create!(project: solo_project, minutes: 15, label: "only")
    assert_equal solo.id, solo_project.entries.sole.id

    built_project = Project.create!(name: "Built")
    assoc_name = [:entries].first
    built_entries = built_project.public_send(assoc_name)
    built_entries.build(minutes: 45, label: "unsaved")
    assert_equal [45], built_entries.pluck(:minutes)
    assert_equal 45, built_entries.pick(:minutes)
  end

  test "tableless ActiveModel::Model exposes persisted? false unless inherited or included" do
    form = DraftForm.new(title: "Plan")
    assert_equal false, form.persisted?
    assert form.valid?
    form.assign_attributes(title: "")
    refute form.valid?

    rec = VirtualRecord.new(label: "kept")
    assert_equal true, rec.persisted?

    aliased = AliasedPersistedRecord.new
    assert_equal false, aliased.persisted?
  end

  test "carried test helper retains migration require, qualified consts, and superclass" do
    gw = TimedGateway.new
    assert_equal true, gw.migration_loaded?
    assert_equal "tick-42", gw.tick
  end

  test "ActiveJob limits_concurrency replay and ruby2_keywords initialize" do
    assert_equal 1, ThrottledJob.concurrency_limit
    assert_equal 120, ThrottledJob.concurrency_duration
    assert_equal :discard, ThrottledJob.concurrency_on_conflict
    assert_equal "ThrottledJob/7:default", ThrottledJob.new(7).concurrency_key
    assert_equal "ThrottledJob/7:fast", ThrottledJob.new(7, mode: :fast).concurrency_key
    assert ThrottledJob.new(7).concurrency_limited?

    restored = ThrottledJob.new.deserialize({
      "job_class" => "ThrottledJob",
      "job_id" => "job-1",
      "queue_name" => "default",
      "executions" => 0,
      "arguments" => [
        7,
        {
          "mode" => { "_aj_serialized" => "ActiveJob::Serializers::SymbolSerializer", "value" => "fast" },
          "_aj_ruby2_keywords" => ["mode"]
        }
      ]
    })
    assert_equal "ThrottledJob/7:fast", restored.concurrency_key
    refute_nil restored.arguments_json
    refute restored.arguments_json.empty?

    # Re-deserializing a different payload invalidates cached hydrated arguments
    restored.deserialize({
      "job_class" => "ThrottledJob",
      "job_id" => "job-2",
      "queue_name" => "default",
      "executions" => 0,
      "arguments" => [8]
    })
    assert_equal [8], restored.arguments
    assert_equal "ThrottledJob/8:default", restored.concurrency_key

    # Re-deserializing the same payload preserves in-place edits and explicit assignments
    restored.arguments << 99
    restored.deserialize({
      "job_class" => "ThrottledJob",
      "job_id" => "job-2b",
      "queue_name" => "default",
      "executions" => 0,
      "arguments" => [8]
    })
    assert_equal [8, 99], restored.arguments

    restored.arguments = [11]
    restored.deserialize({
      "job_class" => "ThrottledJob",
      "job_id" => "job-2c",
      "queue_name" => "default",
      "executions" => 0,
      "arguments" => [8]
    })
    assert_equal [11], restored.arguments
  end

  test "Array#+ across distinct classes keeps union type without breaking non-model receiver" do
    Project.create!(name: "Tracked")
    assert_equal [], GroupLookup.find_entries("Unassigned")
  end

  def tz_ancestor_names(obj)
    obj.class.ancestors.map(&:name)
  end

  test "TimeZone#tzinfo returns real TZInfo::Timezone when tzinfo is installed" do
    tz = ActiveSupport::TimeZone["America/Sao_Paulo"].tzinfo
    assert_equal "America/Sao_Paulo", tz.name
    assert_includes tz_ancestor_names(Object.new), "Object"
    ancestors = tz_ancestor_names(tz)
    unless ancestors.include?("ActiveSupport::TimeZoneInfo")
      assert_includes ancestors, "TZInfo::Timezone"
    end
  end

  test "helper module t delegation and ActionController::Base.logger=" do
    assert_equal "Hello, Ada", NoticesHelper.greeting_label
    original = ActionController::Base.logger
    custom = ActiveSupport::Logger.new(StringIO.new)
    begin
      ActionController::Base.logger = custom
      assert_equal custom, ActionController::Base.logger
    ensure
      ActionController::Base.logger = original
    end
  end

  test "session.id persists across requests and rotates on reset_session" do
    post ping_session_path
    assert_response :success
    first_id = response.body
    refute first_id.empty?
    assert_equal first_id, session.id.to_s
    assert_equal ["seen"], session.keys

    post ping_session_path
    assert_equal first_id, response.body

    post sessions_path
    assert_response :success
    rotated_id = response.body
    refute_equal first_id, rotated_id
    assert_equal rotated_id, session.id.to_s
    assert_equal ["actor"], session.keys

    cookie_session = ActionDispatch::Session.new
    cookie_session["user"] = "ada"
    sid_before = cookie_session.id.public_id
    raw_cookie = ActionDispatch::CookieStore.cookie_value(cookie_session, "_test_session")
    restored = ActionDispatch::CookieStore.restore(raw_cookie, "_test_session")
    assert_equal sid_before, restored.id.public_id
    restored.clear
    restored["user"] = "bob"
    refute_equal sid_before, restored.id.public_id
    raw_after_clear = ActionDispatch::CookieStore.cookie_value(restored, "_test_session")
    restored_after_clear = ActionDispatch::CookieStore.restore(raw_after_clear, "_test_session")
    assert_equal restored.id.public_id, restored_after_clear.id.public_id
    refute_equal sid_before, restored_after_clear.id.public_id
  end

  test "named_routes, RouteSet draw_paths/draw, and IntegrationTest#process" do
    assert Rails.application.routes.named_routes.key?(:projects)
    refute Rails.application.routes.named_routes.key?(:nonexistent_route)
    projects_desc = Rails.application.routes.named_routes[:projects]
    assert_equal "GET", projects_desc.verb
    assert_equal "/projects(.:format)", projects_desc.path.spec.to_s
    assert_equal({ controller: "projects", action: "index" }, projects_desc.defaults)

    api_desc = Rails.application.routes.named_routes[:api_keys]
    assert_equal "api_keys", api_desc.defaults[:controller]
    raw_desc = Rails.application.routes.named_routes[:raw_project]
    assert_equal "/raw/:id", raw_desc.path.spec.to_s
    admin_desc = Rails.application.routes.named_routes[:admin_only]
    assert_equal "GET", admin_desc.verb
    assert_equal "/admin_only(.:format)", admin_desc.path.spec.to_s
    assert_equal({ controller: "projects", action: "index" }, admin_desc.defaults)

    set = ActionDispatch::Routing::RouteSet.new
    set.draw_paths = Rails.application.routes.draw_paths
    set.draw { get "/old", to: "legacy#index", as: :old }
    assert set.named_routes.key?(:old)
    set.draw do
      draw :extra
      concern :commentable do
        resources :comments, only: [:index]
      end
      namespace :admin do
        resources :posts, controller: :articles, only: [:index]
        resources :legacy, controller: "/legacy_posts", only: [:index]
        controller :reports do
          get :summary
        end
      end
      resources :items, module: :catalog, only: [:index]
      resources :articles, only: [], concerns: :commentable, defaults: { format: :json }
      resource :profile, only: [], concerns: :commentable, defaults: { format: :json } do
        get :stats
      end
    end
    refute set.named_routes.key?(:old)
    actions = set.routes.map { |r| [r.path.spec.to_s, r.defaults[:controller], r.defaults[:action]] }
    assert_includes actions, ["/internal/audits(.:format)", "internal/audits", "index"]
    assert_includes actions, ["/internal/audits/:id(.:format)", "internal/audits", "show"]
    assert_includes actions, ["/admin/posts(.:format)", "admin/articles", "index"]
    assert_includes actions, ["/admin/legacy(.:format)", "legacy_posts", "index"]
    assert_includes actions, ["/admin/summary(.:format)", "admin/reports", "summary"]
    assert_includes actions, ["/items(.:format)", "catalog/items", "index"]
    assert_includes actions, ["/articles/:article_id/comments(.:format)", "comments", "index"]
    assert_includes actions, ["/profile/stats(.:format)", "profiles", "stats"]
    article_comments = set.routes.find { |r| r.path.spec.to_s == "/articles/:article_id/comments(.:format)" }
    assert_equal :json, article_comments.defaults[:format]
    profile_comments = set.routes.find { |r| r.path.spec.to_s == "/profile/comments(.:format)" }
    assert_equal :json, profile_comments.defaults[:format]

    process :get, projects_path
    assert_response :success
    assert_equal "ok", response.body
  end

  test "reflect_on_all_associations, indexes, check constraints, columns, migration_context, and DatabaseConfigurations" do
    all = Project.reflect_on_all_associations
    assert_equal [:entries], all.map(&:name)
    assert_equal [:entries], Project.reflect_on_all_associations(:has_many).map(&:name)
    assert_equal [], Project.reflect_on_all_associations(:belongs_to)

    assert_equal :project, Entry.reflect_on_association(:project)&.name
    assert_equal [:project], Entry.reflect_on_all_associations.map(&:name)
    assert_equal [:project], Entry.reflect_on_all_associations(:belongs_to).map(&:name)

    conn = ActiveRecord::Base.connection
    entry_indexes = conn.indexes(:entries)
    assert_includes entry_indexes.map(&:columns), ["project_id", "minutes"]

    launched = conn.columns(:projects).find { |c| c.name == "launched_at" }
    assert_equal :datetime, launched.type

    # Ensure unrelated table named `aentries`, triggers, and sqlite_sequence survive rebuilds
    conn.execute("CREATE TABLE aentries (id INTEGER PRIMARY KEY, note TEXT)")
    conn.execute("INSERT INTO aentries (note) VALUES ('keep-me')")
    conn.execute("CREATE TABLE trigger_hits (id INTEGER PRIMARY KEY, val INTEGER)")
    conn.execute("CREATE TRIGGER entries_after_insert AFTER INSERT ON entries BEGIN INSERT INTO trigger_hits (val) VALUES (NEW.minutes); END")

    p = Project.create!(name: "Checked")
    conn.execute("INSERT INTO entries (id, project_id, minutes, created_at, updated_at) VALUES (100, #{p.id}, 10, '2026-01-01', '2026-01-01')")
    conn.execute("DELETE FROM entries WHERE id = 100")

    conn.add_check_constraint(:entries, "minutes >= 0", name: "chk_entries_non_negative")
    assert_includes conn.check_constraints(:entries).map(&:name), "chk_entries_non_negative"
    assert_equal [["keep-me"]], conn.select_rows("SELECT note FROM aentries")
    assert_raises(StandardError) do
      conn.execute("INSERT INTO entries (project_id, minutes, created_at, updated_at) VALUES (#{p.id}, -5, '2026-01-01', '2026-01-01')")
    end
    conn.execute("INSERT INTO entries (project_id, minutes, created_at, updated_at) VALUES (#{p.id}, 25, '2026-01-01', '2026-01-01')")
    assert_equal 101, conn.select_value("SELECT MAX(id) FROM entries").to_i
    assert_includes conn.select_rows("SELECT val FROM trigger_hits").map(&:first), 25

    conn.remove_check_constraint(:entries, name: "chk_entries_non_negative")
    refute_includes conn.check_constraints(:entries).map(&:name), "chk_entries_non_negative"

    # Column-level CHECK constraint + compact `CREATE TABLE name(...)` syntax
    conn.execute("CREATE TABLE compact_items(id INTEGER PRIMARY KEY, n INTEGER CONSTRAINT nonnegative CHECK (n >= 0))")
    assert_includes conn.check_constraints(:compact_items).map(&:name), "nonnegative"
    conn.remove_check_constraint(:compact_items, name: "nonnegative")
    assert_equal [], conn.check_constraints(:compact_items)

    # Atomic rollback preserves original table when view blocks rename
    conn.execute("CREATE VIEW compact_items_view AS SELECT * FROM compact_items")
    conn.execute("INSERT INTO compact_items (n) VALUES (7)")
    assert_raises(StandardError) do
      conn.add_check_constraint(:compact_items, "n > 0", name: "chk_pos")
    end
    assert_equal [[7]], conn.select_rows("SELECT n FROM compact_items")

    # Self-referencing FK table is guarded against rebuild inside an open transaction
    conn.execute("CREATE TABLE tree_nodes (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES tree_nodes(id) ON DELETE CASCADE)")
    conn.execute("INSERT INTO tree_nodes (id, parent_id) VALUES (1, NULL), (2, 1)")
    ActiveRecord::Base.transaction do
      assert_raises(ActiveRecord::StatementInvalid) do
        conn.add_check_constraint(:tree_nodes, "id > 0", name: "chk_tree_pos")
      end
    end
    assert_equal [[1, nil], [2, 1]], conn.select_rows("SELECT id, parent_id FROM tree_nodes ORDER BY id")

    # Recording SQL write (`update`) during `change` rollback raises IrreversibleMigration without executing
    conn.execute("CREATE TABLE counters (id INTEGER PRIMARY KEY, n INTEGER NOT NULL)")
    conn.execute("INSERT INTO counters (id, n) VALUES (1, 10)")
    write_mig = WriteSqlMigration.new
    write_mig.migrate(:up)
    assert_equal 11, conn.select_value("SELECT n FROM counters WHERE id = 1").to_i
    assert_raises(ActiveRecord::IrreversibleMigration) { write_mig.migrate(:down) }
    assert_equal 11, conn.select_value("SELECT n FROM counters WHERE id = 1").to_i

    # Transactional migrations preserve ON DELETE CASCADE behavior
    conn.execute("CREATE TABLE fk_parents (id INTEGER PRIMARY KEY)")
    conn.execute("CREATE TABLE fk_children (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES fk_parents(id) ON DELETE CASCADE)")
    conn.execute("INSERT INTO fk_parents (id) VALUES (1)")
    conn.execute("INSERT INTO fk_children (id, parent_id) VALUES (10, 1)")
    cascade_proxy = ActiveRecord::MigrationProxy.new("ReplaceParentMigration", 20260103000001, nil)
    cascade_proxy.define_singleton_method(:migration) { ReplaceParentMigration.new }
    pool = ActiveRecord::Base.connection_pool
    pool.migration_context.send(:run_one, cascade_proxy, :up)
    assert_equal [], conn.select_rows("SELECT id FROM fk_children")

    # add_reference / add_belongs_to with non-NULL default and foreign_key inside transactional migration
    conn.execute("CREATE TABLE owners (id INTEGER PRIMARY KEY)")
    conn.execute("INSERT INTO owners (id) VALUES (7)")
    conn.execute("CREATE TABLE ref_items (id INTEGER PRIMARY KEY, label TEXT)")
    conn.execute("INSERT INTO ref_items (id, label) VALUES (1, 'existing')")
    ref_proxy = ActiveRecord::MigrationProxy.new("AddOwnerReferencesMigration", 20260103000002, nil)
    ref_proxy.define_singleton_method(:migration) { AddOwnerReferencesMigration.new }
    pool.migration_context.send(:run_one, ref_proxy, :up)
    assert_equal [[1, "existing", 7, 7]], conn.select_rows("SELECT id, label, owner_id, backup_owner_id FROM ref_items")
    assert_includes pool.migration_context.get_all_versions, 20260103000002
    assert_equal 2, conn.foreign_keys(:ref_items).length

    bad_ref_proxy = ActiveRecord::MigrationProxy.new("AddInvalidOwnerReferenceMigration", 20260103000003, nil)
    bad_ref_proxy.define_singleton_method(:migration) { AddInvalidOwnerReferenceMigration.new }
    pool.migration_context.send(:run_one, bad_ref_proxy, :up)
    assert_equal [[1, 999]], conn.select_rows("SELECT id, broken_owner_id FROM ref_items")
    assert_includes pool.migration_context.get_all_versions, 20260103000003
    assert_raises(StandardError) { conn.execute("INSERT INTO ref_items (id, owner_id) VALUES (2, 12345)") }

    conn.execute("UPDATE ref_items SET backup_owner_id = NULL")
    conn.execute("DELETE FROM owners WHERE id = 7")
    assert_equal [], conn.select_rows("SELECT id FROM ref_items")

    # add_reference with table-level CHECK constraint, dependent VIEW, case-variant name, and non-ASCII table names
    conn.execute("INSERT INTO owners (id) VALUES (7)")
    conn.execute("CREATE TABLE checked_items (id INTEGER PRIMARY KEY, label TEXT, CHECK (id > 0))")
    conn.execute("INSERT INTO checked_items (id, label) VALUES (1, 'ok')")
    conn.execute("CREATE VIEW checked_items_view AS SELECT id, label FROM checked_items")
    ActiveRecord::Base.transaction do
      conn.add_reference(:CHECKED_ITEMS, :owner, foreign_key: true, default: 7)
    end
    assert_equal [[1, "ok", 7]], conn.select_rows("SELECT id, label, owner_id FROM checked_items")
    assert_equal [[1, "ok"]], conn.select_rows("SELECT id, label FROM checked_items_view")
    assert_equal 1, conn.check_constraints(:checked_items).length

    conn.execute('CREATE TABLE "ä" (id INTEGER PRIMARY KEY)')
    conn.execute('INSERT INTO "ä" (id) VALUES (7)')
    conn.execute('CREATE TABLE "Ä" (id INTEGER PRIMARY KEY, note TEXT)')
    conn.execute('INSERT INTO "Ä" (id, note) VALUES (1, \'row\')')
    ActiveRecord::Base.transaction do
      conn.add_reference("Ä", :owner, foreign_key: { to_table: "ä" }, default: 7)
    end
    assert_raises(StandardError) { conn.execute('DELETE FROM "ä" WHERE id = 7') }

    ActiveRecord::Migration.suppress_messages do
      pool.migration_context.run(:up, 20260102000001)
    end
    assert_includes conn.column_names(:projects), "notes"
    assert_includes pool.migration_context.get_all_versions, 20260102000001
    assert_includes conn.indexes(:projects).map(&:columns), ["notes"]

    ActiveRecord::Migration.suppress_messages do
      pool.migration_context.migrate(0)
    end
    refute_includes conn.column_names(:projects), "notes"
    refute_includes pool.migration_context.get_all_versions, 20260102000001

    # Repeating down when schema_migrations is empty is a no-op
    ActiveRecord::Migration.suppress_messages do
      pool.migration_context.run(:down, 20260102000001)
    end

    raw = {
      "development" => {
        "primary" => { "adapter" => "sqlite3", "database" => "storage/dev.sqlite3" },
        "queue" => "sqlite3:storage/dev_queue.sqlite3",
        "hidden_tasks" => { "adapter" => "sqlite3", "database" => "storage/hidden.sqlite3", "database_tasks" => false }
      },
      "test" => {
        "primary" => { "adapter" => "sqlite3", "database" => "storage/test.sqlite3" },
        "explicit_url" => { "url" => "sqlite3:storage/explicit.sqlite3" }
      }
    }
    prev_url = ENV["DATABASE_URL"]
    begin
      ENV.delete("DATABASE_URL")
      configs = ActiveRecord::DatabaseConfigurations.new(raw)
      assert_equal "storage/test.sqlite3", configs.configs_for(name: "primary").database
      assert_equal "storage/dev_queue.sqlite3", configs.configs_for(env_name: "development", name: "queue").database
      assert_nil configs.configs_for(env_name: "development", name: "hidden_tasks")
      assert_equal "storage/hidden.sqlite3", configs.configs_for(env_name: "development", name: "hidden_tasks", include_hidden: true).database

      ENV["DATABASE_URL"] = "sqlite3:storage/override.sqlite3"
      overridden = ActiveRecord::DatabaseConfigurations.new(raw)
      assert_equal "storage/override.sqlite3", overridden.configs_for(env_name: "test", name: "primary").database
      assert_equal "storage/dev.sqlite3", overridden.configs_for(env_name: "development", name: "primary").database

      explicit_primary = ActiveRecord::DatabaseConfigurations.new({ "test" => { "primary" => { "url" => "sqlite3:storage/explicit.sqlite3" } } })
      assert_equal "storage/explicit.sqlite3", explicit_primary.configs_for(env_name: "test", name: "primary").database

      url_only = ActiveRecord::DatabaseConfigurations.new({})
      assert_equal "storage/override.sqlite3", url_only.configs_for(name: "primary").database
    ensure
      prev_url.nil? ? ENV.delete("DATABASE_URL") : ENV["DATABASE_URL"] = prev_url
    end
  end
end
"##;

#[test]
fn cruby_collection_proxy_turbo_render_active_model_jobs_and_test_helpers() {
    let app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", SCHEMA)
            .write("db/migrate/20260102000001_add_notes_to_projects.rb", MIGRATION_RB)
            .write(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\nend\n",
            )
            .write(
                "app/models/application_record.rb",
                "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
            )
            .write(
                "app/jobs/application_job.rb",
                "class ApplicationJob < ActiveJob::Base\nend\n",
            )
            .write("app/models/project.rb", PROJECT_RB)
            .write("app/models/owned_record.rb", OWNED_RECORD_RB)
            .write("app/models/entry.rb", ENTRY_RB)
            .write("app/models/concerns/always_persisted.rb", PERSISTED_CONCERN_RB)
            .write("app/models/virtual_record.rb", VIRTUAL_RECORD_RB)
            .write("app/models/aliased_persisted_record.rb", ALIASED_PERSISTED_RECORD_RB)
            .write("app/models/draft_form.rb", DRAFT_FORM_RB)
            .write("app/models/unassigned_group.rb", UNASSIGNED_GROUP_RB)
            .write("app/models/group_lookup.rb", GROUP_LOOKUP_RB)
            .write("app/jobs/throttled_job.rb", THROTTLED_JOB_RB)
            .write("app/helpers/notices_helper.rb", NOTICES_HELPER_RB)
            .write("app/controllers/projects_controller.rb", PROJECTS_CONTROLLER_RB)
            .write("app/controllers/api_keys_controller.rb", API_KEYS_CONTROLLER_RB)
            .write("app/controllers/sessions_controller.rb", SESSIONS_CONTROLLER_RB)
            .write("app/views/projects/updated.turbo_stream.erb", UPDATED_TURBO_STREAM_ERB)
            .write("app/views/projects/show.html.erb", SHOW_HTML_ERB)
            .write("app/views/projects/show.turbo_stream.erb", SHOW_TURBO_STREAM_ERB)
            .write("config/initializers/inflections.rb", INFLECTIONS_RB)
            .write("config/locales/en.yml", LOCALE_EN_YML)
            .write("config/routes/extra.rb", EXTRA_ROUTES_RB)
            .write("config/routes.rb", ROUTES_RB)
            .write("test/support/fake_gateway.rb", FAKE_GATEWAY_HELPER_RB)
            .write("test/test_helper.rb", TEST_HELPER_RB)
            .write("test/models/cruby_parity_suite_test.rb", PARITY_TEST_RB)
    };

    let errors = app().check_errors();
    assert!(errors.is_empty(), "unexpected check errors: {errors:#?}");
    app()
        .run_tests(&["test/models/cruby_parity_suite_test.rb"])
        .assert_passes();
}

#[test]
fn named_routes_omits_controller_and_action_for_endpoint_refused_routes() {
    let app_dir = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/health_proc", to: ->(_env) { [200, {}, ["ok"]] }, as: :health_proc
  get "/:endpoint", to: "projects#index", as: :endpoint_seg, constraints: { endpoint: /(\d)\1/ }
end
"#,
        );
    let (out, _errors) = app_dir.emit(roundhouse::project::BuildTarget::Ruby);
    let routes_rb = std::fs::read_to_string(out.join("config/routes.rb")).unwrap();
    assert!(
        routes_rb.contains(r#""health_proc" => ["GET", "/health_proc(.:format)", "", ""]"#),
        "expected empty controller/action for endpoint-refused route, got:\n{routes_rb}"
    );
    assert!(
        routes_rb.contains(r#""endpoint_seg" => ["GET", "/:endpoint(.:format)", "projects", "index"]"#),
        "expected controller/action preserved for :endpoint segment route, got:\n{routes_rb}"
    );
}
