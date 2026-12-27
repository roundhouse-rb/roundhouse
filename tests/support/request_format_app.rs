//! The format a request asks for, set, sent by an XMLHttpRequest and named by an extension, as Rails 8.1.4 answers:
//! `TEST` passes unchanged in the same app under Rails.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/feeds_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/feeds/forced(.:format)\", to: \"feeds#forced\"\n  get \"/feeds/list(.:format)\", to: \"feeds#list\"\n  get \"/feeds/asks(.:format)\", to: \"feeds#asks\"\n  get \"/feeds/missing(.:format)\", to: \"feeds#missing\"\n  get \"/feeds/typed(.:format)\", to: \"feeds#typed\"\n  get \"/feeds/headed(.:format)\", to: \"feeds#headed\"\n  get \"/feeds/aliased\", to: \"feeds#aliased\"\n",
        )
        .write(
            "app/controllers/feeds_controller.rb",
            r##"class FeedsController < ApplicationController
  before_action :force_json, only: :forced
  rescue_from ActionController::UnknownFormat do
    request.format = :html
    respond_to do |format|
      format.any { render plain: "no such page", status: :not_found }
    end
  end

  def forced
    respond_to do |format|
      format.html { render plain: "html" }
      format.json { render json: { forced: request.format == :json, asked: request.format.json? } }
    end
  end

  def list
    respond_to do |format|
      format.json { render json: { list: 1 } }
    end
  end

  def asks
    render plain: [request.format.html?, request.format.json?, request.format.csv?, request.format.to_s].join(",")
  end

  def typed
    respond_to do |format|
      format.html { render plain: "in html", status: :not_found }
      format.json { render json: { a: 1 } }
      format.rss { render plain: "<rss/>" }
      format.js { render json: { a: 1 } }
      format.jpeg { head :ok }
    end
  end

  def headed
    respond_to do |format|
      format.html { head :ok, { "X-Kind" => "html" } }
      format.json { head :no_content }
    end
  end

  def aliased
    set = (request.format = :jpg)
    respond_to do |format|
      format.html { head :ok }
      format.jpeg { render plain: set.inspect }
    end
  end

  def missing
    respond_to do |format|
      format.csv { head :ok }
    end
  end

  private

  def force_json
    request.format = :json
  end
end
"##,
        )
        .write(
            TEST,
            r##"require "test_helper"

class FeedsControllerTest < ActionDispatch::IntegrationTest
  test "a format the controller sets" do
    get "/feeds/forced"
    assert_equal "{\"forced\":true,\"asked\":true}", response.body
    get "/feeds/forced.csv"
    assert_equal "{\"forced\":true,\"asked\":true}", response.body
    get "/feeds/forced", headers: { "Accept" => "text/html" }
    assert_equal "{\"forced\":true,\"asked\":true}", response.body
    get "/feeds/missing.xml"
    assert_response :not_found
    assert_equal "no such page", response.body
  end

  test "an XMLHttpRequest's list is read with a star in it" do
    sent = { "Accept" => "application/json, text/javascript, */*; q=0.01" }
    get "/feeds/list", headers: sent.merge("X-Requested-With" => "XMLHttpRequest")
    assert_response :success
    assert_equal "{\"list\":1}", response.body
    get "/feeds/list", headers: { "Accept" => "text/javascript, text/html, application/xml, text/xml, */*", "X-Requested-With" => "XMLHttpRequest" }
    assert_response :success
    get "/feeds/list", headers: sent
    assert_response :not_found
  end

  test "a body in an arm has the arm's type" do
    get "/feeds/typed"
    assert_response :not_found
    assert_equal "text/html", response.media_type
    assert_equal "in html", response.body
    get "/feeds/typed.json"
    assert_equal "application/json", response.media_type
    get "/feeds/typed.rss"
    assert_equal "application/rss+xml", response.media_type
    get "/feeds/typed.js", headers: { "X-Requested-With" => "XMLHttpRequest" }
    assert_equal "text/javascript", response.media_type
    get "/feeds/headed", headers: { "Accept" => "text/javascript, text/html, */*", "X-Requested-With" => "XMLHttpRequest" }
    assert_response :success
    assert_equal "text/html", response.media_type
    assert_equal "html", response.headers["X-Kind"]
    get "/feeds/aliased"
    assert_equal ":jpg", response.body
    get "/feeds/typed.jpg"
    assert_response :success
    assert_equal "image/jpeg", response.media_type
  end

  test "a format an extension names" do
    get "/feeds/asks"
    assert_equal "true,false,false,text/html", response.body
    get "/feeds/asks.csv"
    assert_equal "false,false,true,text/csv", response.body
    get "/feeds/asks.md"
    assert_equal "false,false,false,text/markdown", response.body
    get "/feeds/asks.json"
    assert_equal "false,true,false,application/json", response.body
  end
end
"##,
        )
}
