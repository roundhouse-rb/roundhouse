//! Regression tests for Roundhouse v63 CRuby performance & Rubun interop wins:
//! 1. Lazy unscoped `has_many` reader caches its loaded `CollectionProxy` on the
//!    persisted owner (invalidating on mutations/reload/`Child.create!(owner: owner)`)
//!    and routes folded multi-row hydration through `<Target>._hydrate_all(sql)`.
//! 2. `Db` supports opt-in `SQLITE_OPEN_NOMUTEX` via `ROUNDHOUSE_SQLITE_NOMUTEX=1`
//!    while keeping main's default SQLite cache/mmap and MemoryStore size defaults.
//! 3. `Rails::MemoryStore` defaults to 512 MiB, treats plain `Date` (including
//!    inside `Data.define`) as deeply immutable (`ImmutableBox` zero-copy), and
//!    zero-copies already-frozen `String`/`SafeString` on write.
//! 4. `ActionView::Base._form_with_entry` skips `ActionView::Base.new` allocation
//!    unless spied/reopened, while preserving `form_with` spy observability.
//! 5. Layout block streaming (`render_yield_into`) appends directly to `io`.
//! 6. CRuby emit produces `type_hints.json` conforming to Rubun schema v1.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :hosts do |t|
    t.string :name, null: false
  end
  create_table :workers do |t|
    t.integer :host_id, null: false
    t.string :label, null: false
    t.date :started_on
    t.timestamps null: false
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const APPLICATION_CONTROLLER: &str = "class ApplicationController < ActionController::Base\nend\n";

const HOST_MODEL: &str = r#"class Host < ApplicationRecord
  has_many :workers
  scope :named, -> { order(:name) }
end
"#;

const WORKER_MODEL: &str = r#"class Worker < ApplicationRecord
  belongs_to :host
end
"#;

const HOSTS_CONTROLLER: &str = r#"class HostsController < ApplicationController
  def show
    @host = Host.find(params[:id])
  end
end
"#;

const LAYOUT_PARTIAL: &str = "<div class=\"shell\"><%= yield %></div>\n";
const SHOW_VIEW: &str = r#"<%= render layout: "hosts/shell" do %>
<%= form_with url: "/hosts", method: :post do |f| %>
  <%= f.text_field :name %>
<% end %>
<span><%= @host.name %></span>
<% end %>
"#;

const ROUTES: &str = "Rails.application.routes.draw do\n  resources :hosts, only: [:show]\nend\n";

#[test]
fn cruby_perf_v63_has_many_cache_hydrate_all_nomutex_form_yield_and_type_hints() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", ROUTES)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/controllers/application_controller.rb", APPLICATION_CONTROLLER)
        .write("app/models/host.rb", HOST_MODEL)
        .write("app/models/worker.rb", WORKER_MODEL)
        .write("app/controllers/hosts_controller.rb", HOSTS_CONTROLLER)
        .write("app/views/hosts/_shell.html.erb", LAYOUT_PARTIAL)
        .write("app/views/hosts/show.html.erb", SHOW_VIEW)
        .write(
            "test/models/v63_perf_test.rb",
            r##"require "test_helper"
require "json"

class V63PerfTest < ActiveSupport::TestCase
  Snapshot = Data.define(:dates, :title)

  test "folded has_many lazy load routes through _hydrate_all and preloaded proxy reuses cache" do
    host = Host.create!(name: "vm-1")
    Worker.create!(host: host, label: "w1", started_on: Date.new(2026, 12, 25))
    Worker.create!(host: host, label: "w2", started_on: Date.new(2026, 12, 26))

    reloaded = Host.find(host.id)
    hydrate_calls = 0
    spy_active = true
    Worker.singleton_class.prepend(Module.new do
      define_method(:_hydrate_all) do |sql|
        hydrate_calls += 1 if spy_active
        super(sql)
      end
    end)
    begin
      sqls = Db.capture_sql do
        first = reloaded.workers
        assert_equal %w[w1 w2], first.map(&:label).sort
      end
      assert_equal 1, sqls.length, "expected 1 SQL query for lazy has_many read, got #{sqls.inspect}"
      assert_equal 1, hydrate_calls, "expected folded has_many lazy load to call Worker._hydrate_all"
    ensure
      spy_active = false
    end

    # Preloaded has_many caches the CollectionProxy and stays fresh after reload/destroy_all
    preloaded = Host.includes(:workers).find(host.id)
    assert_same preloaded.workers, preloaded.workers
    Worker.create!(host: preloaded, label: "w3")
    preloaded.reload
    assert_equal %w[w1 w2 w3], preloaded.workers.map(&:label).sort
    preloaded.workers.destroy_all
    assert_equal 0, preloaded.workers.size
  end

  test "MemoryStore default 32 MiB budget, frozen Date zero-copy, mutable Date isolation, and zero-copy frozen strings" do
    assert_equal 32 * 1024 * 1024, Rails::MemoryStore::DEFAULT_MAX_BYTES
    store = Rails::MemoryStore.new
    pkt = Snapshot.new(dates: [Date.new(2026, 12, 25).freeze].freeze, title: "ok".freeze)
    store.write("snap", pkt)
    assert_same pkt, store.read("snap")

    # Unfrozen Date remains isolated against marshal_load mutation
    mutable_date = Date.new(2026, 12, 25)
    store.write("mdate", mutable_date)
    mutable_date.marshal_load(Date.new(2000, 1, 1).marshal_dump)
    assert_equal Date.new(2026, 12, 25), store.read("mdate")

    frozen_str = "hello-frozen".freeze
    store.write("fstr", frozen_str)
    assert_same frozen_str, store.read_str("fstr")

    # render_yield_into rolls back partial streamed output on exception
    buf = +"prefix:"
    assert_raises(RuntimeError) do
      ActionView::ViewHelpers.render_yield_into(buf, ->(io = nil) { io << "partial"; raise "boom" })
    end
    assert_equal "prefix:", buf
  end

  test "Db cache limits and ROUNDHOUSE_SQLITE_NOMUTEX override work cleanly" do
    assert_equal 1024, Db::STMT_CACHE_CAP
    assert_equal 1024, Db::QC_MAX_ENTRIES
    assert_equal 4 * 1024 * 1024, Db::QC_MAX_ENTRY_BYTES
    assert_equal 32 * 1024 * 1024, Db::QC_MAX_TOTAL_BYTES

    prev = ENV["ROUNDHOUSE_SQLITE_NOMUTEX"]
    ENV["ROUNDHOUSE_SQLITE_NOMUTEX"] = "1"
    begin
      conn = Db.open_connection
      begin
        assert_equal 1, conn.execute("SELECT 1")[0][0]
      ensure
        conn.close
      end
    ensure
      ENV["ROUNDHOUSE_SQLITE_NOMUTEX"] = prev
    end
  end

  test "emitted type_hints.json conforms to Rubun schema v1 with models, associations, and views" do
    path = File.expand_path("../../type_hints.json", __dir__)
    assert File.file?(path), "expected type_hints.json at emitted app root"
    doc = JSON.parse(File.read(path))
    assert_equal 1, doc["schema_version"]
    assert_equal "roundhouse", doc["generator"]
    host_hint = doc.dig("classes", "Host")
    assert_equal "ar_model", host_hint["kind"]
    assert_equal({ "type" => "string", "nullable" => false }, host_hint.dig("ar_columns", "name"))
    assert_equal({ "relation" => "Worker" }, host_hint.dig("methods", "instance", "workers", "return"))
    assert_equal({ "relation" => "Host" }, host_hint.dig("methods", "singleton", "named", "return"))
    worker_hint = doc.dig("classes", "Worker")
    assert_equal({ "type" => "date", "nullable" => true }, worker_hint.dig("ar_columns", "started_on"))
    assert_equal({ "class" => "Host" }, worker_hint.dig("methods", "instance", "host", "return"))
    view_hint = doc.dig("classes", "Views::Hosts")
    assert view_hint, "expected Views::Hosts entry in type_hints.json"
    into_params = view_hint.dig("methods", "singleton", "show_into", "params")
    assert_equal "io", into_params[0]["name"]
    assert_equal "string", into_params[0]["type"]
  end
end

class V63ViewPerfTest < ActionDispatch::IntegrationTest
  test "ActionView::Base._form_with_entry skips allocation unless observed and layout streams" do
    host = Host.create!(name: "vm-view")

    before_count = nil
    after_count = nil
    GC.disable
    begin
      before_count = ObjectSpace.each_object(ActionView::Base).count
      get "/hosts/#{host.id}"
      after_count = ObjectSpace.each_object(ActionView::Base).count
    ensure
      GC.enable
    end
    assert_equal 200, response.status
    assert_equal before_count, after_count, "expected unobserved form_with render not to allocate ActionView::Base"
    assert_includes response.body, "<div class=\"shell\">"
    assert_includes response.body, "<span>vm-view</span>"
    assert_includes response.body, "<form "

    # Spying on ActionView::Base#form_with flips observation on
    seen = 0
    orig = ActionView::Base.instance_method(:form_with)
    ActionView::Base.define_method(:form_with) do
      seen += 1
      nil
    end
    begin
      get "/hosts/#{host.id}"
      assert_equal 200, response.status
      assert_equal 1, seen, "expected spied ActionView::Base#form_with to be invoked"
    ensure
      ActionView::Base.define_method(:form_with, orig)
    end
  end
end
"##,
        )
        .run_test("test/models/v63_perf_test.rb");

    run.assert_passes();
}
