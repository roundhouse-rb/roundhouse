//! End-to-end CRuby compiler, lowering, and test harness parity checks (Wave 22b):
//! - String-keyed `[]=` model attribute writes on ruby-family targets
//! - Transactional test rollback (`raise ActiveRecord::Rollback`)
//! - Test class `attr_reader`/`attr_accessor`, nested body class scoping & names,
//!   and preserved `require "puma"` / `Rails.application.call(env)`
//! - Controller helper `render action_name, status: ...` template dispatch
//! - Helper module `respond_to?(:<controller_helper_method>)` delegation
//! - `link_to(..., **opts)` and expression-position `tag.<el>(..., **opts)`
//! - Block-form route `redirect { |_params, request| Helper.location(request) }`
//! - Scoped `has_many` preloading in `_preload_dispatch`
//! - CRuby `RequestDispatch` `public/` static file serving and `set-cookie` header

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_wave22b_compiler_parity() {
    emit_and_run::real_blog()
        .write("public/offline.html", "<!doctype html><h1>Offline</h1><a href=\"/\">Retry</a>\n")
        .write(
            "app/models/legacy_redirect.rb",
            r##"class LegacyRedirect
  def self.location(request)
    qs = request.query_string.to_s
    qs.empty? ? "/articles" : "/articles?#{qs}"
  end
end
"##,
        )
        .edit(
            "app/models/article.rb",
            "has_many :comments",
            "has_many :recent_comments, -> { order(id: :desc) }, class_name: \"Comment\", foreign_key: :article_id\n  has_many :comments",
        )
        .write(
            "app/helpers/probe_helper.rb",
            r##"module ProbeHelper
  def admin_badge_visible?
    respond_to?(:current_admin?) && current_admin?
  end
end
"##,
        )
        .write(
            "app/controllers/probes_controller.rb",
            r##"class ProbesController < ApplicationController
  helper_method :current_admin?

  def show
    @as_link = params[:link] == "1"
    session[:probe_seen] = "yes"
    cookies[:probe_cookie] = "v1"
    render_current(:unprocessable_entity)
  end

  private

  def current_admin?
    params[:admin] == "1"
  end

  def render_current(status)
    render action_name, status: status
  end
end
"##,
        )
        .write(
            "app/views/probes/show.html.erb",
            r##"<% badge = { class: "chip badge-on", data: { fact: "badge-ok" }, title: "Shared" } %>
<div class="probe-wrap">
  <%= @as_link ? link_to("memória", "/articles", **badge) : tag.span("memória", **badge) %>
  <% if admin_badge_visible? %>
    <span class="admin-only">ADM</span>
  <% end %>
</div>
"##,
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"old_articles\", to: redirect { |_params, request| LegacyRedirect.location(request) }\n  get \"probes/show\", to: \"probes#show\"\n",
        )
        .write(
            "test/models/wave22b_compiler_parity_test.rb",
            r##"require "test_helper"

class Wave22bCompilerParityTest < ActionDispatch::IntegrationTest
  attr_accessor :probe_label

  Reply = Struct.new(:code, :body)

  class CustomError < StandardError
  end

  class NestedHelper
    def build
      Reply.new(200, "ok")
    end
  end

  setup do
    @probe_label = "ready"
  end

  test "model string-keyed []= writes columns" do
    article = Article.new
    article["title"] = "From String Key"
    article["body"] = "Body text"
    assert_equal "From String Key", article.title
    assert_equal "Body text", article.body
  end

  test "attr_accessor, nested classes, constant scope, and qualified error class names work" do
    assert_equal "ready", probe_label
    self.probe_label = "updated"
    assert_equal "updated", probe_label
    reply = NestedHelper.new.build
    assert_equal 200, reply.code
    assert_equal "ok", reply.body
    assert_equal "Wave22bCompilerParityTest::CustomError", CustomError.name
  end

  test "render action_name helper, helper respond_to?, **badge in link_to/tag.span, set-cookie, and public static files" do
    get "/probes/show", params: { link: "1", admin: "1" }
    assert_response :unprocessable_entity
    assert_select "a.chip.badge-on[href='/articles'][data-fact='badge-ok'][title='Shared']", text: "memória"
    assert_select "span.admin-only", text: "ADM"
    set_cookie = response.headers["set-cookie"].to_s
    assert_includes set_cookie, "probe_cookie=v1"
    assert_includes set_cookie, "#{Rails.application.session_cookie_key}="

    get "/probes/show", params: { link: "0", admin: "0" }
    assert_response :unprocessable_entity
    assert_select "span.chip.badge-on[data-fact='badge-ok'][title='Shared']", text: "memória"
    assert_select "span.admin-only", 0

    get "/offline.html"
    assert_response :success
    assert_select "a[href='/']", text: "Retry"
  end

  test "block redirect with _params and constant helper preserves query string" do
    get "/old_articles?page=2"
    assert_response :moved_permanently
    assert_redirected_to "/articles?page=2"
  end

  test "scoped has_many preloads in batch with order preserved" do
    a1 = Article.create!(title: "A1", body: "Long enough article body 1")
    a2 = Article.create!(title: "A2", body: "Long enough article body 2")
    c1 = Comment.create!(article_id: a1.id, commenter: "u1", body: "first comment")
    c2 = Comment.create!(article_id: a1.id, commenter: "u2", body: "second comment")
    c3 = Comment.create!(article_id: a2.id, commenter: "u3", body: "only comment")

    loaded = Article.where(id: [a1.id, a2.id]).includes(:recent_comments).order(:id).to_a
    assert loaded[0].recent_comments_loaded?
    assert loaded[1].recent_comments_loaded?
    assert_equal [c2.id, c1.id], loaded[0].recent_comments.map(&:id)
    assert_equal [c3.id], loaded[1].recent_comments.map(&:id)
  end

  test "Rails.application responds to Rack #call" do
    status, _headers, body = Rails.application.call({
      "REQUEST_METHOD" => "GET",
      "PATH_INFO" => "/offline.html",
      "QUERY_STRING" => "",
      "HTTP_HOST" => "www.example.com",
      "rack.url_scheme" => "http",
      "rack.input" => StringIO.new(""),
    })
    assert_equal 200, status
    joined = +""
    body.each { |chunk| joined << chunk.to_s }
    assert_includes joined, "Offline"
  end

  test "first transactional test creates row that rolls back before second test" do
    Article.connection.execute("ALTER TABLE articles ADD COLUMN temp_wave22b_col TEXT")
    cols = Article.connection.columns("articles").map(&:name)
    assert_includes cols, "temp_wave22b_col"
  end

  test "second transactional test does not see rolled-back DDL from first test" do
    cols = Article.connection.columns("articles").map(&:name)
    refute_includes cols, "temp_wave22b_col"
  end
end
"##,
        )
        .run_test("test/models/wave22b_compiler_parity_test.rb")
        .assert_passes();
}

#[test]
fn cruby_preserves_puma_test_requires_in_preamble() {
    let (dir, _errors) = emit_and_run::real_blog()
        .write(
            "test/models/puma_require_probe_test.rb",
            "require \"test_helper\"\nrequire \"puma\"\nrequire \"puma/server\"\n\nclass PumaRequireProbeTest < ActiveSupport::TestCase\n  test \"ok\" do\n    assert true\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let emitted = std::fs::read_to_string(dir.join("test/models/puma_require_probe_test.rb"))
        .expect("emitted puma_require_probe_test.rb");
    assert!(emitted.contains("require \"puma\""), "{emitted}");
    assert!(emitted.contains("require \"puma/server\""), "{emitted}");
}
