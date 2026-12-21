//! `format.js` in a `respond_to`: the action's `.js.erb` rendered as `text/javascript`, refused after it renders for a
//! GET no XMLHttpRequest asked for (Rails' `verify_same_origin_request`, which `protect_from_forgery` appends). The
//! expected answers are Rails 8.1.4's for the same controller and template under `load_defaults 8.1`: an XHR GET and an
//! `Accept: text/javascript` XHR answer the template, `j` escaping for the script and `<%= %>` escaping that again
//! (`alert("a \&quot;q\&quot; t")`); a plain GET of the same URL answers 422. A `render plain:` in a js arm
//! and a `headers["Content-Type"]` of JavaScript are refused the same way; `skip_after_action :verify_same_origin_request`
//! lifts the check. Shared by `emit_and_run::format_js` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/controllers/articles_controller.rb",
            "  def show\n  end\n",
            "  def show\n    respond_to do |format|\n      format.html\n      format.js\n    end\n  end\n",
        )
        .write(
            "app/views/articles/show.js.erb",
            "alert(\"<%= j @article.title %>\");\n<%= j raw(\"<b>x</b>\") %>|<%= j content_tag(:b, \"x\") %>|<%= j pluralize(2, %(q\"t)) %>|<%= j h(%(a\"<b)) %>\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/scripts/arm\" => \"scripts#arm\"\n  get \"/scripts/header\" => \"scripts#header\"\n  get \"/open_scripts/arm\" => \"open_scripts#arm\"\n  get \"/scripts/with_body\" => \"scripts#with_body\"\n  get \"/scripts/assigned\" => \"scripts#assigned\"\n  get \"/two_skips/arm\" => \"two_skips#arm\"\n",
        )
        .write(
            "app/controllers/scripts_controller.rb",
            "class ScriptsController < ApplicationController\n  def arm\n    respond_to { |format| format.js { render plain: \"alert(1)\" } }\n  end\n\n  def header\n    headers[\"Content-Type\"] = \"text/javascript\"\n    render plain: \"x\"\n  end\n\n  def with_body\n    respond_to { |format| format.js { render body: \"alert(1)\" } }\n  end\n\n  def assigned\n    respond_to { |format| format.js { self.response_body = \"alert(1)\" } }\n  end\nend\n",
        )
        .write(
            "app/controllers/open_scripts_controller.rb",
            "class OpenScriptsController < ScriptsController\n  skip_after_action :verify_same_origin_request\nend\n",
        )
        .write(
            "app/controllers/two_skips_controller.rb",
            "class TwoSkipsController < ScriptsController\n  skip_after_action :verify_same_origin_request, only: :show\n  skip_after_action :verify_same_origin_request, only: :arm\nend\n",
        )
        .write(TEST, TEST_BODY)
}

pub const TEST: &str = "test/controllers/format_js_controller_test.rb";

const TEST_BODY: &str = r#"require "test_helper"

class FormatJsControllerTest < ActionDispatch::IntegrationTest
  setup do
    @article = articles(:one)
    @article.update!(title: %(a "q" t))
  end

  test "an XHR GET renders the action's js template as text/javascript" do
    get article_url(@article, format: :js), xhr: true
    assert_response :success
    assert_equal "text/javascript; charset=utf-8", response.content_type
    assert_equal %(alert("a \\&quot;q\\&quot; t");\n<b>x<\\/b>|<b>x<\\/b>|2 q\\&quot;ts|a&quot;&lt;b\n), response.body
  end

  test "an XHR asking for text/javascript gets the js template" do
    get article_url(@article), headers: { "Accept" => "text/javascript" }, xhr: true
    assert_response :success
    assert_equal "text/javascript; charset=utf-8", response.content_type
  end

  test "a GET no XMLHttpRequest asked for is refused after it renders" do
    get article_url(@article, format: :js)
    assert_response 422
  end

  test "render plain in a js arm answers text/javascript, and only to an XHR" do
    get "/scripts/arm", headers: { "Accept" => "text/javascript" }, xhr: true
    assert_response :success
    assert_equal "text/javascript; charset=utf-8", response.content_type
    assert_equal "alert(1)", response.body
    get "/scripts/arm", headers: { "Accept" => "text/javascript" }
    assert_response 422
  end

  test "a Content-Type header the action sets is what the check reads" do
    get "/scripts/header"
    assert_response 422
    get "/scripts/header", xhr: true
    assert_response :success
    assert_equal "text/javascript", response.content_type
  end

  test "render body and an assigned response_body in a js arm answer text/javascript, and only to an XHR" do
    %w[/scripts/with_body /scripts/assigned].each do |path|
      get path, headers: { "Accept" => "text/javascript" }, xhr: true
      assert_response :success
      assert_equal "text/javascript; charset=utf-8", response.content_type
      assert_equal "alert(1)", response.body
      get path, headers: { "Accept" => "text/javascript" }
      assert_response 422
    end
  end

  test "skips with different only: lists each lift the check for their actions" do
    get "/two_skips/arm", headers: { "Accept" => "text/javascript" }
    assert_response :success
  end

  test "skip_after_action lifts the check" do
    get "/open_scripts/arm", headers: { "Accept" => "text/javascript" }
    assert_response :success
    assert_equal "alert(1)", response.body
  end

  test "the html arm still answers html" do
    get article_url(@article)
    assert_response :success
    assert_equal "text/html; charset=utf-8", response.content_type
  end
end
"#;
