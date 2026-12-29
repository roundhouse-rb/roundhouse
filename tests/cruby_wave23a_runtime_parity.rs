//! Integration tests for CRuby runtime & test-harness parity (Wave 23a):
//! - `ActionController::Base#render(body:)` keyword argument and non-textual
//!   `Content-Type` preservation (without appending `; charset=utf-8`).
//! - `CgiIo.parse_request` reading chunked request bodies when
//!   `CONTENT_LENGTH` is absent and `HTTP_TRANSFER_ENCODING` is `chunked`.
//! - `TestBase#travel` advancing relative to `ActiveSupport.now`.
//! - Integration `post ..., params: {...}, as: :json` populating
//!   `request.raw_post` / `RAW_POST_DATA`.
//! - Quoted table/column identifiers in `ActiveRecord::Relation#select` and
//!   default `SELECT "table".* FROM "table"` SQL.
//! - UTF-8 preservation on `Db.column_text` / `column_text_opt` for NUL-bearing
//!   UTF-8 strings stored as SQLite BLOBs.
//! - `ActionView::Template::Error`, `ActiveRecord::Base#model_name` instance
//!   delegator, `ActiveModel::Type::Boolean#cast`, `Connection#delete`, and
//!   `update_columns` for dynamically added columns.
//! - `Turbo::StreamsChannel.broadcast_render_later_to` rendering emitted
//!   `.turbo_stream.erb` partials and honoring `suppressing_turbo_broadcasts`.
//! - `GlobalID::Locator::UnscopedLocator` and `GlobalID::Locator.use`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_wave23a_runtime_parity() {
    let app = emit_and_run::real_blog()
        .write(
            "app/controllers/probes_controller.rb",
            r#"class ProbesController < ApplicationController
  skip_forgery_protection

  def git_refs
    render body: "001e# service=git-upload-pack\n0000",
           content_type: "application/x-git-upload-pack-advertisement",
           status: :ok
  end

  def raw_json
    render json: { raw: request.raw_post, ok: true }
  end
end
"#,
        )
        .write(
            "app/views/articles/_signal.turbo_stream.erb",
            r#"<%= turbo_stream.replace dom_id(article, :signal) do %><span><%= article.title %></span><% end %>
"#,
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/git_refs\", to: \"probes#git_refs\"\n  post \"/raw_json\", to: \"probes#raw_json\"\n",
        )
        .write(
            "test/controllers/probes_controller_test.rb",
            r#"require "test_helper"
require "stringio"

class CustomArticleLocator < GlobalID::Locator::UnscopedLocator
  def initialize(cache)
    @cache = cache
  end

  def locate(gid, options = {})
    @cache[gid.model_id] || super
  end
end

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "render body kwarg preserves binary payload and non-textual content type" do
    get "/git_refs"
    assert_response :success
    assert_equal "001e# service=git-upload-pack\n0000", response.body
    assert_equal "application/x-git-upload-pack-advertisement", response.content_type
  end

  test "cgi_io reads chunked request body when CONTENT_LENGTH is omitted" do
    env = {
      "REQUEST_METHOD" => "POST",
      "PATH_INFO" => "/raw_json",
      "CONTENT_TYPE" => "application/json",
      "HTTP_TRANSFER_ENCODING" => "chunked"
    }
    parsed = CgiIo.parse_request(env, StringIO.new('{"ping":1}'))
    assert_equal '{"ping":1}', parsed[:raw_body]
    assert_equal 1, parsed[:params]["ping"]
  end

  test "post as json populates request.raw_post" do
    post "/raw_json", params: { jsonrpc: "2.0", method: "ping" }, as: :json
    assert_response :success
    data = JSON.parse(response.body)
    assert_equal true, data["ok"]
    parsed_raw = JSON.parse(data["raw"])
    assert_equal "2.0", parsed_raw["jsonrpc"]
    assert_equal "ping", parsed_raw["method"]
  end

  test "relation quotes table and selected column identifiers" do
    assert_includes Article.all.to_sql, 'SELECT "articles".* FROM "articles"'
    assert_includes Article.select(:id, :title).to_sql, 'SELECT "articles"."id", "articles"."title" FROM "articles"'
  end

  test "column_text re-tags valid UTF-8 strings containing NUL bytes" do
    art = Article.create!(title: "Ação\0NUL", body: "Corpo suficientemente longo para validação.")
    reloaded = Article.find(art.id)
    assert_equal Encoding::UTF_8, reloaded.title.encoding
    joined = [reloaded.title, " · fim"].join
    assert_includes joined, "Ação"
  end

  test "model_name instance delegator, Template::Error, ActiveModel::Type, Connection#delete and dynamic update_columns" do
    art = Article.create!(title: "Inicial", body: "Corpo suficientemente longo para validação.")
    assert_equal "Article", art.model_name.name
    assert ActionView::Template::Error < StandardError

    bool_type = ActiveModel::Type::Boolean.new
    assert_equal false, bool_type.cast(0)
    assert_equal true, bool_type.cast(0.0)
    assert_equal false, bool_type.cast("0")
    assert_equal false, bool_type.cast("false")
    assert_equal true, bool_type.cast("1")
    assert_nil bool_type.cast("")

    Article.connection.add_column :articles, :extra_note, :string
    Article.reset_column_information
    art.update_columns(title: "Atualizado", extra_note: "nota extra")
    row = Article.connection.select_rows("SELECT title, extra_note FROM articles WHERE id = #{art.id}").first
    assert_equal ["Atualizado", "nota extra"], row

    deleted = Article.connection.delete("DELETE FROM articles WHERE id = #{art.id}")
    assert_equal 1, deleted
  end

  test "broadcast_render_later_to renders turbo_stream partial and respects suppressing_turbo_broadcasts" do
    art = Article.create!(title: "Vivo", body: "Corpo suficientemente longo para validação.")
    Broadcasts.reset_log!
    Turbo::StreamsChannel.broadcast_render_later_to("loop:page", partial: "articles/signal", locals: { article: art })
    assert_equal 0, Broadcasts.log.length
    perform_enqueued_jobs do
      Turbo::StreamsChannel.broadcast_render_later_to("loop:page", partial: "articles/signal", locals: { article: art })
    end
    assert_equal 1, Broadcasts.log.length
    assert_equal %(<turbo-stream action="replace" target="signal_article_#{art.id}"><template><span>Vivo</span></template></turbo-stream>\n), Broadcasts.log.first[:payload]

    Broadcasts.reset_log!
    Article.suppressing_turbo_broadcasts do
      Turbo::StreamsChannel.broadcast_render_later_to("loop:page", partial: "articles/signal", locals: { article: art })
      Turbo::StreamsChannel.broadcast_replace_to("loop:page", target: "x", html: "y")
    end
    assert_equal 0, Broadcasts.log.length

    seen = []
    Turbo::StreamsChannel.stub(:broadcast_refresh_later_to, ->(*streams, **) { seen << streams }) do
      Turbo::StreamsChannel.broadcast_refresh_later_to("board:1")
    end
    assert_equal [["board:1"]], seen
  end

  test "GlobalID::Locator.use dispatches to custom locator" do
    art = Article.create!(title: "Cached", body: "Corpo suficientemente longo para validação.")
    cache = { art.id.to_s => art }
    GlobalID::Locator.use(GlobalID.app, CustomArticleLocator.new(cache))
    found = GlobalID::Locator.locate("gid://#{GlobalID.app}/Article/#{art.id}")
    assert_same art, found
  end
end
"#,
        );

    let run = app.run_test("test/controllers/probes_controller_test.rb");
    run.assert_passes();
}
