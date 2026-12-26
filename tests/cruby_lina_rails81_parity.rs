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
            r#"atom_feed do |feed|
  feed.title "Blog Feed"
  @articles.each do |article|
    feed.entry(article) do |entry|
      entry.title article.title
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
            "  get \"/rack_ping\", to: ->(env) { [200, { \"content-type\" => \"text/plain\", \"X-Echo-Path\" => env[\"PATH_INFO\"] }, [\"pong\"]] }\n  post \"/streams/broadcast\", to: \"streams#broadcast\"\n  resources :articles do",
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
        run.errors.len() == 2
            && run.errors.iter().any(|e| e.contains("lambda endpoint"))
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

    # UploadedFile#read(length, outbuf) clears outbuf and returns nil at EOF
    uf = ActionDispatch::Http::UploadedFile.new("hello", "hello.txt", "text/plain")
    buf = +"seed"
    assert_equal "hel", uf.read(3, buf)
    assert_equal "hel", buf
    assert_equal "lo", uf.read(3, buf)
    assert_nil uf.read(3, buf)
    assert_equal "", buf
  end
end
"#,
        )
        .run_test("test/models/lina_shards_test.rb")
        .assert_passes();
}
