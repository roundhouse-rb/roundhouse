//! CRuby Rails 8.1 parity regressions from driving 100% pass rate across
//! multi-tenant / mounted Rails 8.1 suites (`--target ruby`).
//!
//! Covers:
//! 1. Interleaved lambda/block and symbol `before_action` ordering, concrete
//!    parent controller inherited `render :new` vs explicit `render template:`,
//!    `flash.clear`, and RFC 4648 `Base64.strict_decode64` rejection vs lax
//!    `decode64`/`urlsafe_decode64`.
//! 2. `respond_to` `:atom` + `atom_feed` rendering on CRuby (keeping the
//!    strict-target refusal diagnostic intact).
//! 3. Self-referential `joins(:parent)` aliasing (`parents_nodes`),
//!    `Relation#in_order_of`, and `strip_select_subqueries` avoiding spurious
//!    outer joins on `(SELECT ...)` subqueries inside `where` + `includes`.
//! 4. Repeated multi-item segment pattern constraints (`/[a-z]+(-[a-z]+)*/`),
//!    inline Rack lambda route endpoints (`to: ->(env) { ... }`) with
//!    case-insensitive Rack headers, and `turbo_stream.*_all` (`targets=`).
//! 5. `RouteHelpers` `script_name:` override (direct and `**splat` kwargs
//!    without leaking `script_name` into the query string), `IntegrationTest#app`
//!    Rack dispatch, and multi-database SQLite shard routing via
//!    `config/database.yml`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[test]
fn before_action_lambda_order_concrete_parent_render_flash_clear_and_base64() {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do",
            "  get \"/ordered\", to: \"ordered#show\"\n  get \"/child_new\", to: \"child_items#new\"\n  resources :articles do",
        )
        .write(
            "app/controllers/ordered_controller.rb",
            r##"class OrderedController < ApplicationController
  before_action :step_one
  before_action -> { @trace << :lambda_two }
  before_action :step_three

  def show
    flash[:notice] = "temp"
    flash.clear
    render plain: "#{@trace.join(",")}|empty=#{flash.empty?}"
  end

  private

  def step_one
    @trace = [:one]
  end

  def step_three
    @trace << :three
  end
end
"##,
        )
        .write(
            "app/controllers/parent_items_controller.rb",
            r#"class ParentItemsController < ApplicationController
  def new
    @label = self.class.name
    render :new
  end
end
"#,
        )
        .write(
            "app/controllers/child_items_controller.rb",
            r#"class ChildItemsController < ParentItemsController
end
"#,
        )
        .write(
            "app/views/parent_items/new.html.erb",
            "parent-template:<%= @label %>",
        )
        .write(
            "app/views/child_items/new.html.erb",
            "child-template:<%= @label %>",
        )
        .write(
            "test/integration/lina_controller_and_runtime_parity_test.rb",
            r#"require "test_helper"
require "base64"

class LinaControllerAndRuntimeParityTest < ActionDispatch::IntegrationTest
  test "lambda before_action runs in declaration order and flash.clear empties flash" do
    get "/ordered"
    assert_response :success
    assert_equal "one,lambda_two,three|empty=true", response.body
  end

  test "concrete subclass inherits action render :new using subclass view" do
    get "/child_new"
    assert_response :success
    assert_includes response.body, "child-template:ChildItemsController"
  end

  test "Base64.strict_decode64 rejects invalid length/padding/chars while lax decoders succeed" do
    assert_equal "hello", Base64.strict_decode64("aGVsbG8=")
    assert_raises(ArgumentError) { Base64.strict_decode64("abc") }
    assert_raises(ArgumentError) { Base64.strict_decode64("aGVs\nbG8=") }
    assert_raises(ArgumentError) { Base64.strict_decode64("a=VsbG8=") }
    assert_raises(ArgumentError) { Base64.strict_decode64("aGV$bG8=") }
    assert_equal "hello", Base64.decode64("aGVs\nbG8=")
    assert_equal "hello", Base64.urlsafe_decode64("aGVsbG8")
  end
end
"#,
        )
        .run_test("test/models/lina_controller_and_runtime_parity_test.rb")
        .assert_passes();
}

#[test]
fn atom_feed_renders_xml_on_cruby() {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do",
            "  get \"/feed\", to: \"feeds#index\", defaults: { format: :atom }\n  resources :articles do",
        )
        .write(
            "app/controllers/feeds_controller.rb",
            r#"class FeedsController < ApplicationController
  def index
    @articles = Article.order(:id).to_a
  end
end
"#,
        )
        .write("app/views/feeds/index.html.erb", "<p>HTML Feed</p>")
        .write(
            "app/views/feeds/index.atom.builder",
            r#"atom_feed("xmlns:dc" => "urn:dc") do |feed|
  feed.title "Blog Feed"
  feed.dc :creator, "Ada"
  @articles.each do |article|
    feed.entry(article) do |entry|
      entry.title article.title
      entry.content(type: "xhtml") { |xhtml| xhtml.p "in a div" }
    end
  end
end
"#,
        )
        .write(
            "test/integration/lina_atom_feed_test.rb",
            r#"require "test_helper"

class LinaAtomFeedTest < ActionDispatch::IntegrationTest
  test "atom format renders atom_feed XML" do
    Article.create!(title: "Atom Entry", body: "Long enough body text for validation")
    get "/feed.atom"
    assert_response :success
    assert_includes response.body, "<title>Blog Feed</title>"
    assert_includes response.body, "<title>Atom Entry</title>"
    assert_includes response.body, "  <dc:creator>Ada</dc:creator>\n"
    # Each feed names itself: Rails 8.1.4.1's answers for this request
    assert_includes response.body, "  <id>tag:www.example.com,2005:/feed</id>\n"
    assert_includes response.body, "  <link rel=\"alternate\" type=\"text/html\" href=\"http://www.example.com\"/>\n"
    assert_includes response.body, "  <link rel=\"self\" type=\"application/atom+xml\" href=\"http://www.example.com/feed.atom\"/>\n"
    entry = Article.order(:id).last
    assert_includes response.body, "    <id>tag:www.example.com,2005:Article/#{entry.id}</id>\n"
    assert_includes response.body, "    <link rel=\"alternate\" type=\"text/html\" href=\"http://www.example.com/articles/#{entry.id}\"/>\n"
    assert_includes response.body, "      <div xmlns=\"http://www.w3.org/1999/xhtml\">\n        <p>in a div</p>\n      </div>\n"
  end
end
"#,
        )
        .run_test("test/models/lina_atom_feed_test.rb")
        .assert_runs_reporting("atom_feed");
}

#[test]
fn self_join_alias_in_order_of_and_subquery_eager_load() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "nodes", force: :cascade do |t|
    t.string "name", null: false
    t.integer "parent_id"
  end
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/models/node.rb",
            r#"class Node < ApplicationRecord
  belongs_to :parent, class_name: "Node", optional: true
  has_many :children, class_name: "Node", foreign_key: :parent_id

  def self.children_of_name(parent_name)
    joins(:parent).where(parents_nodes: { name: parent_name }).order(:id).pluck(:name)
  end
end
"#,
        )
        .run_ruby(
            r#"
root = Node.create!(name: "root")
child_a = Node.create!(name: "alpha", parent: root)
child_b = Node.create!(name: "beta", parent: root)

# Self-join alias (`joins(:parent)`) must not collide with base table `nodes`
joined = Node.children_of_name("root")
raise "self-join failed: #{joined.inspect}" unless joined == ["alpha", "beta"]

# Relation#in_order_of preserves explicit ordering and filters to listed values
ordered = Node.all.in_order_of(:id, [child_b.id, root.id, child_a.id]).pluck(:name)
raise "in_order_of failed: #{ordered.inspect}" unless ordered == ["beta", "root", "alpha"]

# Subquery referencing "nodes"."id" inside WHERE combined with includes(:parent)
sub = Node.includes(:parent).where("nodes.id IN (SELECT \"nodes\".\"id\" FROM \"nodes\" WHERE \"nodes\".\"parent_id\" = #{root.id})").order(:id).to_a
raise "subquery includes failed: #{sub.map(&:name).inspect}" unless sub.map(&:name) == ["alpha", "beta"]
raise "subquery parent preload failed" unless sub.all? { |n| n.parent&.id == root.id }

# Primary raw_connection.transaction at Db._txn_depth == 0 + requires_new: true
raise "expected primary depth 0" unless Db._txn_depth == 0
Node.connection.raw_connection.transaction do
  raise "expected depth 0 inside raw" unless Db._txn_depth == 0
  Node.create!(name: "raw-outer")
  Node.transaction(requires_new: true) do
    Node.create!(name: "raw-inner-rolled-back")
    raise ActiveRecord::Rollback
  end
  raise "expected depth 0 after requires_new" unless Db._txn_depth == 0
end
raise "raw-outer missing" unless Node.where(name: "raw-outer").exists?
raise "raw-inner leaked" if Node.where(name: "raw-inner-rolled-back").exists?

puts "OK"
"#,
        )
        .assert_passes();
}

#[test]
fn repeated_segment_pattern_constraint_script_name_and_integration_app() {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do",
            "  get \"/codes/:code\", to: \"codes#show\", constraints: { code: /[a-z]+(-[a-z]+)*/ }\n  resources :articles do",
        )
        .write(
            "app/controllers/codes_controller.rb",
            r#"class CodesController < ApplicationController
  def show
    render plain: "code=#{params[:code]}"
  end
end
"#,
        )
        .write(
            "test/integration/lina_routing_and_script_name_test.rb",
            r#"require "test_helper"

class LinaRoutingAndScriptNameTest < ActionDispatch::IntegrationTest
  test "repeated multi-item segment pattern constraint matches grouped repetitions" do
    get "/codes/alpha"
    assert_response :success
    assert_equal "code=alpha", response.body

    get "/codes/alpha-beta-gamma"
    assert_response :success
    assert_equal "code=alpha-beta-gamma", response.body

    get "/codes/alpha-"
    assert_response :not_found
  end

  test "script_name override works directly and through **splat without leaking into query string" do
    assert_equal "/tenant/articles", articles_path(script_name: "/tenant")
    opts = { script_name: "/tenant", page: 2 }
    assert_equal "/tenant/articles?page=2", articles_path(**opts)
    assert_equal "/articles?page=2", articles_path(script_name: "", page: 2)
  end

  test "IntegrationTest#app returns a Rack-callable app" do
    status, _headers, body = app.call({
      "REQUEST_METHOD" => "GET",
      "PATH_INFO" => "/articles",
      "SCRIPT_NAME" => "",
      "QUERY_STRING" => "",
      "HTTP_HOST" => "www.example.com",
      "rack.url_scheme" => "http",
      "rack.input" => StringIO.new("")
    })
    assert_equal 200, status
    chunks = []
    body.each { |c| chunks << c }
    refute_empty chunks.join
  end
end
"#,
        )
        .run_test("test/models/lina_routing_and_script_name_test.rb")
        .assert_passes();
}

#[test]
fn inline_rack_lambda_route_and_turbo_stream_all_on_cruby() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do",
            "  get \"/rack_ping\", to: ->(env) { [200, { \"content-type\" => \"text/plain\", \"X-Echo-Path\" => env[\"PATH_INFO\"] }, [\"pong\"]] }\n  get \"/rack_items/:id\", to: ->(env) { [200, { \"content-type\" => \"text/plain\" }, [env.fetch(\"action_dispatch.request.path_parameters\")[:id]]] }\n  post \"/streams/broadcast\", to: \"streams#broadcast\"\n  resources :articles do",
        )
        .write(
            "app/controllers/streams_controller.rb",
            r#"class StreamsController < ApplicationController
  def broadcast
    respond_to do |format|
      format.turbo_stream do
        render turbo_stream: [
          turbo_stream.append_all(".items", html: "<li>hi</li>"),
          turbo_stream.remove_all(".stale")
        ]
      end
    end
  end
end
"#,
        )
        .write(
            "test/integration/lina_rack_lambda_and_turbo_all_test.rb",
            r#"require "test_helper"

class LinaRackLambdaAndTurboAllTest < ActionDispatch::IntegrationTest
  test "inline Rack lambda route executes and exposes case-insensitive headers" do
    get "/rack_ping"
    assert_response :success
    assert_equal "pong", response.body
    assert_equal "/rack_ping", response.headers["x-echo-path"]
    assert_equal "/rack_ping", response.headers["X-Echo-Path"]
    get "/rack_items/42"
    assert_equal "42", response.body
  end

  test "turbo_stream *_all helpers emit targets attribute" do
    post "/streams/broadcast", headers: { "Accept" => "text/vnd.turbo-stream.html" }
    assert_response :success
    assert_includes response.body, 'action="append" targets=".items"'
    assert_includes response.body, 'action="remove" targets=".stale"'
  end
end
"#,
        )
        .run_test("test/models/lina_rack_lambda_and_turbo_all_test.rb");

    assert!(
        run.errors.len() == 3
            && run.errors.iter().filter(|e| e.contains("lambda endpoint")).count() == 2
            && run.errors.iter().any(|e| e.contains("format.turbo_stream")),
        "expected only strict-target lambda endpoint + turbo_stream *_all diagnostics, got:\n{}",
        run.errors.join("\n")
    );
    assert!(
        run.program_succeeded(),
        "emitted CRuby test failed:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
}

#[test]
fn secondary_sqlite_db_routing_on_cruby() {
    emit_and_run::real_blog()
        .write(
            "config/database.yml",
            r#"default: &default
  adapter: sqlite3
  pool: 5

secondary_base: &secondary_base
  <<: *default
  database: storage/test_secondary.sqlite3
  schema_dump: schema.rb

test:
  primary:
    <<: *default
    database: storage/test_primary.sqlite3
  secondary:
    <<: *secondary_base
"#,
        )
        .edit(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base",
            "class ApplicationRecord < ActiveRecord::Base\n  connects_to shards: { default: { writing: :primary }, secondary: { writing: :secondary } }",
        )
        .write(
            "app/jobs/article_deser_retry_job.rb",
            r#"class ArticleDeserRetryJob < ApplicationJob
  self.queue_adapter = :test
  retry_on ActiveJob::DeserializationError, wait: 0, attempts: 3

  def perform(article)
    $deser_retry_seen ||= []
    $deser_retry_seen << article.title
  end
end
"#,
        )
        .write(
            "test/integration/lina_shards_test.rb",
            r#"require "test_helper"

class LinaShardsTest < ActionDispatch::IntegrationTest
  test "transitive YAML merge and secondary SQLite shard route writes and transaction_open? independently" do
    Article.create!(title: "Primary Only", body: "Long enough body text for validation")
    ApplicationRecord.connected_to(shard: :secondary, role: :writing) do
      Article.create!(title: "Secondary Only", body: "Long enough body text for validation")
      assert_equal ["Secondary Only"], Article.pluck(:title)
      Article.transaction do
        assert Db.transaction_open?
        Article.create!(title: "Rolled Back", body: "Long enough body text for validation")
        raise ActiveRecord::Rollback
      end
      assert_equal ["Secondary Only"], Article.pluck(:title)
    end
    assert_includes Article.pluck(:title), "Primary Only"
    refute_includes Article.pluck(:title), "Secondary Only"

    # prevent_writes raises ActiveRecord::ReadOnlyError on both primary and secondary shards
    assert_raises(ActiveRecord::ReadOnlyError) do
      ApplicationRecord.connected_to(shard: :secondary, role: :writing, prevent_writes: true) do
        Article.create!(title: "Should Fail Secondary", body: "Long enough body text for validation")
      end
    end
    assert_raises(ActiveRecord::ReadOnlyError) do
      ApplicationRecord.connected_to(shard: :default, role: :writing, prevent_writes: true) do
        Article.create!(title: "Should Fail Primary", body: "Long enough body text for validation")
      end
    end

    # Routing scope stack is isolated per fiber on the same thread
    f_role = nil
    f = Fiber.new do
      ApplicationRecord.connected_to(shard: :secondary, role: :writing) do
        Fiber.yield
        f_role = ApplicationRecord.current_shard
      end
    end
    f.resume
    assert_equal :default, ApplicationRecord.current_shard
    f.resume
    assert_equal :secondary, f_role

    # An Enumerator read inside connected_to stays on its shard, and a new thread starts on the default one, as in Rails
    ApplicationRecord.connected_to(shard: :secondary, role: :writing) do
      here = Article.count
      Article.create!(title: "Only on the shard", body: "Long enough body text for validation")
      read = Enumerator.new { |y| y << [ApplicationRecord.current_shard, Article.count] }
      assert_equal [:secondary, here + 1], read.next
      assert_equal :default, Thread.new { ApplicationRecord.current_shard }.value
    end
    assert_equal :default, ApplicationRecord.current_shard

    # UploadedFile#read(length, outbuf) clears outbuf and returns nil at EOF
    uf = ActionDispatch::Http::UploadedFile.new("hello", "hello.txt", "text/plain")
    buf = +"seed"
    assert_equal "hel", uf.read(3, buf)
    assert_equal "hel", buf
    assert_equal "lo", uf.read(3, buf)
    assert_nil uf.read(3, buf)
    assert_equal "", buf

    # UploadedFile.copy_stream advances in-memory upload cursor to EOF
    uf2 = ActionDispatch::Http::UploadedFile.new("abc", "a.txt", "text/plain")
    dst = StringIO.new
    ActionDispatch::Http::UploadedFile.copy_stream(uf2, dst)
    assert_equal "abc", dst.string
    assert uf2.eof?
    assert_nil uf2.read(1)

    # atom_feed normalizes Time/Date schema_date via strftime("%Y-%m-%d")
    feed_xml = ActionView::ViewHelpers.atom_feed(schema_date: Time.utc(2024, 3, 1, 12, 30))
    assert_includes feed_xml, ",2024-03-01:"
    refute_includes feed_xml, "12:30"

    # Cable broadcasting_for and remote_connections internal_channel isolate tenants by active shard
    prim_art = Article.first
    sec_art = nil
    ApplicationRecord.connected_to(shard: :secondary, role: :writing) { sec_art = Article.first }
    prim_addr = ActionCable::Channel::Base.broadcasting_for(prim_art)
    sec_addr = nil
    prim_ic = ActionCable::RemoteConnection.new("u1").internal_channel
    sec_ic = nil
    ApplicationRecord.connected_to(shard: :secondary, role: :writing) do
      sec_addr = ActionCable::Channel::Base.broadcasting_for(sec_art)
      sec_ic = ActionCable::RemoteConnection.new("u1").internal_channel
    end
    refute_equal prim_addr, sec_addr
    assert_includes prim_addr, "shard:default:"
    assert_includes sec_addr, "shard:secondary:"
    refute_equal prim_ic, sec_ic

    # ActiveRecord::Base.transaction(requires_new: true) inside raw_connection.transaction rolls back inner writes on both primary and secondary shards
    primary_depth = Db._txn_depth
    Article.connection.raw_connection.transaction do
      Article.create!(title: "Raw Primary Outer", body: "Long enough body text for validation")
      Article.transaction(requires_new: true) do
        Article.create!(title: "Raw Primary Inner Rolled Back", body: "Long enough body text for validation")
        raise ActiveRecord::Rollback
      end
      assert_equal primary_depth, Db._txn_depth
    end
    assert_includes Article.pluck(:title), "Raw Primary Outer"
    refute_includes Article.pluck(:title), "Raw Primary Inner Rolled Back"

    ApplicationRecord.connected_to(shard: :secondary, role: :writing) do
      assert_equal 0, Db._txn_depth
      Article.connection.raw_connection.transaction do
        Article.create!(title: "Raw Secondary Outer", body: "Long enough body text for validation")
        Article.transaction(requires_new: true) do
          Article.create!(title: "Raw Secondary Inner Rolled Back", body: "Long enough body text for validation")
          raise ActiveRecord::Rollback
        end
        assert_equal 0, Db._txn_depth
      end
      assert_includes Article.pluck(:title), "Raw Secondary Outer"
      refute_includes Article.pluck(:title), "Raw Secondary Inner Rolled Back"
    end

    # Secondary raw_connection.transaction supports nested savepoints and settles on non-local return
    raw_sec = nil
    ApplicationRecord.connected_to(shard: :secondary, role: :writing) do
      raw_sec = Article.connection.raw_connection
      raw_sec.transaction do
        assert Db.transaction_open?
        raw_sec.transaction do
          assert Db.transaction_open?
          Article.create!(title: "Nested Raw", body: "Long enough body text for validation")
        end
      end
      assert_includes Article.pluck(:title), "Nested Raw"

      helper_fn = -> do
        raw_sec.transaction do
          Article.create!(title: "NonLocal Return Raw", body: "Long enough body text for validation")
          return :early
        end
      end
      assert_equal :early, helper_fn.call
      refute Db.transaction_open?
      assert_includes Article.pluck(:title), "NonLocal Return Raw"
      # RawConnection#transaction does not inflate AR Db._txn_depth,
      # while still nesting savepoints safely inside an open raw transaction.
      assert_equal 0, Db._txn_depth
      observed_depths = []
      Article.connection.raw_connection.transaction do
        observed_depths << Db._txn_depth
        assert Article.connection.raw_connection.transaction_active?
        Article.connection.raw_connection.transaction do
          observed_depths << Db._txn_depth
          Article.create!(title: "Inside Nested Raw", body: "Long enough body text for validation")
        end
      end
      assert_equal [0, 0], observed_depths
      assert_includes Article.pluck(:title), "Inside Nested Raw"

      # Subsequent transaction succeeds cleanly (previous transaction was settled)
      Article.transaction do
        Article.create!(title: "After NonLocal", body: "Long enough body text for validation")
      end
      assert_includes Article.pluck(:title), "After NonLocal"
    end

    # retry_on ActiveJob::DeserializationError preserves raw serialized payload arguments across retries
    $deser_retry_seen = []
    ActiveJob.clear_held
    begin
      missing_id = (Article.maximum(:id) || 0) + 500
      gid_app = defined?(GlobalID) && GlobalID.respond_to?(:app) && GlobalID.app ? GlobalID.app : "app"
      payload = {
        "job_class" => "ArticleDeserRetryJob",
        "arguments" => [{ "_aj_globalid" => "gid://#{gid_app}/Article/#{missing_id}" }]
      }
      j = ArticleDeserRetryJob.new
      j.deserialize(payload)
      j.enqueue
      # First execution fails deserializing missing_id and schedules a retry preserving original arguments
      ActiveJob.perform_held([])
      assert_equal [], $deser_retry_seen
      assert_equal 1, ActiveJob::HELD.size
      held_meta = ActiveJob::HELD_SERIALIZED[ActiveJob::HELD.first.object_id]
      assert_equal payload["arguments"], held_meta["arguments"]
      # Create the record with missing_id, then run the held retry — it must deserialize and succeed
      Db.exec("INSERT INTO articles (id, title, body, created_at, updated_at) VALUES (#{missing_id}, 'Recovered Article', 'Body long enough for test', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
      ActiveJob.perform_held([])
      assert_equal ["Recovered Article"], $deser_retry_seen

      # Deserialized held job exposes retained serialized arguments via enqueued_jobs
      ActiveJob.clear_held
      existing = Article.first
      gid_payload = [{ "_aj_globalid" => "gid://#{gid_app}/Article/#{existing.id}" }]
      j2 = ArticleDeserRetryJob.new
      j2.deserialize({ "job_class" => "ArticleDeserRetryJob", "arguments" => gid_payload })
      j2.enqueue
      assert_equal [existing], enqueued_jobs.last[:args]
      assert_equal gid_payload, enqueued_jobs.last["arguments"]

      j3 = ArticleDeserRetryJob.new
      j3.deserialize({ "job_class" => "ArticleDeserRetryJob", "arguments" => [123] })
      j3.enqueue
      assert_equal [123], enqueued_jobs.last[:args]
      assert_equal [123], enqueued_jobs.last["arguments"]
    ensure
      ActiveJob.clear_held
      $deser_retry_seen = nil
    end
  end
end
"#,
        )
        .run_test("test/models/lina_shards_test.rb")
        .assert_passes();
}

#[cfg(unix)]
#[test]
fn shard_resolver_scoping_and_vendor_symlink_containment() {
    use std::os::unix::fs::symlink;
    let tmp = std::env::temp_dir().join(format!(
        "roundhouse-pr3278-sec-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let app_dir = tmp.join("app");
    std::fs::create_dir_all(app_dir.join("config")).unwrap();
    std::fs::create_dir_all(app_dir.join("vendor/icons")).unwrap();
    std::fs::create_dir_all(app_dir.join("app/models")).unwrap();
    std::fs::create_dir_all(app_dir.join("app/controllers")).unwrap();
    std::fs::create_dir_all(app_dir.join("db")).unwrap();
    std::fs::write(app_dir.join("config/master.key"), "SUPER_SECRET_MASTER_KEY").unwrap();
    symlink(
        app_dir.join("config/master.key"),
        app_dir.join("vendor/icons/logo.svg"),
    )
    .unwrap();
    std::fs::write(app_dir.join("vendor/icons/ok.svg"), "<svg/>").unwrap();
    std::fs::write(
        app_dir.join("config/application.rb"),
        r#"module SecApp
  class Application < Rails::Application
    name = :primary
    chosen = name
    config.active_record.shard_resolver = ->(_request) { chosen }
    name = :secondary
    [1].each { |chosen| chosen = :shadowed }
  end
end
"#,
    )
    .unwrap();
    std::fs::write(app_dir.join("config/routes.rb"), "Rails.application.routes.draw do\nend\n").unwrap();
    std::fs::write(
        app_dir.join("db/schema.rb"),
        "ActiveRecord::Schema.define(version: 1) do\nend\n",
    )
    .unwrap();

    let mut app = roundhouse::ingest::ingest_app(&app_dir).expect("ingest_app");
    assert!(
        app.database_refusals.iter().all(|r| r.construct != "shard_resolver"),
        "expected shadowed block param and post-copy write not to refuse shard_resolver: {:?}",
        app.database_refusals
    );
    let resolver_src = app.shard_resolver_source.as_deref().expect("shard_resolver_source");
    assert!(resolver_src.contains("name = :primary"), "got: {resolver_src}");
    assert!(resolver_src.contains("chosen = name"), "got: {resolver_src}");
    assert!(!resolver_src.contains("name = :secondary"), "got: {resolver_src}");

    let _ = roundhouse::session::analyze_and_lower_for(&mut app, roundhouse::project::BuildTarget::Ruby);
    let files = roundhouse::project::target_files(
        &app,
        &app_dir,
        roundhouse::project::BuildTarget::Ruby,
    )
    .expect("target_files");
    assert!(
        files.iter().any(|(p, _)| p == "vendor/icons/ok.svg"),
        "expected regular vendor file to be emitted"
    );
    assert!(
        files.iter().all(|(p, _)| p != "vendor/icons/logo.svg"),
        "expected vendor symlink pointing at config/master.key to be excluded"
    );

    // Receiver-mutating call on a setup local before shard_resolver= must refuse extraction.
    std::fs::write(
        app_dir.join("config/application.rb"),
        r#"module SecApp
  class Application < Rails::Application
    shard = +"primary"
    shard.replace("secondary")
    config.active_record.shard_resolver = ->(_request) { shard.to_sym }
  end
end
"#,
    )
    .unwrap();
    let mutated_app = roundhouse::ingest::ingest_app(&app_dir).expect("ingest_app mutated");
    assert!(
        mutated_app.shard_resolver_source.is_none(),
        "expected mutated setup local not to be emitted as shard_resolver_source"
    );
    assert!(
        mutated_app
            .database_refusals
            .iter()
            .any(|r| r.construct == "shard_resolver"),
        "expected shard_resolver refusal when setup local is mutated in place"
    );

    // Mutating a detached copy (`shard.to_s.replace(...)`) must NOT invalidate `shard`.
    std::fs::write(
        app_dir.join("config/application.rb"),
        r#"module SecApp
  class Application < Rails::Application
    shard = :primary
    shard.to_s.replace("secondary")
    config.active_record.shard_resolver = ->(_request) { shard }
  end
end
"#,
    )
    .unwrap();
    let detached_app = roundhouse::ingest::ingest_app(&app_dir).expect("ingest_app detached");
    assert!(
        detached_app.database_refusals.iter().all(|r| r.construct != "shard_resolver"),
        "detached copy mutation must not refuse shard_resolver: {:?}",
        detached_app.database_refusals
    );
    assert!(detached_app.shard_resolver_source.is_some());

    // Mutating a captured binding INSIDE the preserved resolver lambda must NOT refuse extraction.
    std::fs::write(
        app_dir.join("config/application.rb"),
        r#"module SecApp
  class Application < Rails::Application
    shards = [:primary]
    config.active_record.shard_resolver = ->(_request) {
      shards.push(:secondary)
      shards.first
    }
  end
end
"#,
    )
    .unwrap();
    let inside_lambda_app = roundhouse::ingest::ingest_app(&app_dir).expect("ingest_app inside_lambda");
    assert!(
        inside_lambda_app.database_refusals.iter().all(|r| r.construct != "shard_resolver"),
        "mutation inside preserved resolver lambda must not refuse: {:?}",
        inside_lambda_app.database_refusals
    );
    assert!(inside_lambda_app.shard_resolver_source.is_some());

    // Mutating RHS (`shard = raw.downcase!`) with no later mutation of `raw` extracts cleanly.
    std::fs::write(
        app_dir.join("config/application.rb"),
        r#"module SecApp
  class Application < Rails::Application
    raw = +"PRIMARY"
    shard = raw.downcase!
    config.active_record.shard_resolver = ->(_request) { shard.to_sym }
  end
end
"#,
    )
    .unwrap();
    let rhs_mut_ok = roundhouse::ingest::ingest_app(&app_dir).expect("ingest_app rhs_mut_ok");
    assert!(
        rhs_mut_ok.database_refusals.iter().all(|r| r.construct != "shard_resolver"),
        "expected shard = raw.downcase! without later raw mutation to extract: {:?}",
        rhs_mut_ok.database_refusals
    );
    let rhs_src = rhs_mut_ok.shard_resolver_source.as_deref().expect("shard_resolver_source");
    assert!(rhs_src.contains("raw = +\"PRIMARY\""), "got: {rhs_src}");
    assert!(rhs_src.contains("shard = raw.downcase!"), "got: {rhs_src}");

    // Mutating aliased dependency `raw.replace("secondary")` after `shard = raw.downcase!` must refuse.
    std::fs::write(
        app_dir.join("config/application.rb"),
        r#"module SecApp
  class Application < Rails::Application
    raw = +"PRIMARY"
    shard = raw.downcase!
    raw.replace("secondary")
    config.active_record.shard_resolver = ->(_request) { shard.to_sym }
  end
end
"#,
    )
    .unwrap();
    let rhs_mut_bad = roundhouse::ingest::ingest_app(&app_dir).expect("ingest_app rhs_mut_bad");
    assert!(
        rhs_mut_bad.shard_resolver_source.is_none(),
        "expected later mutation on aliased dependency `raw` to refuse extraction"
    );
    assert!(
        rhs_mut_bad.database_refusals.iter().any(|r| r.construct == "shard_resolver"),
        "expected shard_resolver refusal for later mutation on aliased dependency"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
