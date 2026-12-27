//! A status written to the response before the render. The answers are Rails 8.1.4.1's. Shared with the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/statuses_controller_test.rb";

const ROUTES: &str = r####"  root "articles#index"
  get "/int", to: "statuses#int"
  get "/named_ok", to: "statuses#named_ok"
  get "/named_nil", to: "statuses#named_nil"
  get "/named_200", to: "statuses#named_200"
  get "/rescued", to: "statuses#rescued"
  get "/body", to: "statuses#body"
  get "/sym", to: "statuses#sym"
  get "/own", to: "statuses#own"
  get "/named", to: "statuses#named"
  get "/read", to: "statuses#read"
  get "/plain", to: "statuses#plain"
  get "/headed", to: "statuses#headed"
  get "/sent", to: "statuses#sent"
  get "/html", to: "statuses#html"
  get "/kept", to: "statuses#kept"
"####;

const CONTROLLER: &str = r####"class StatusesController < ApplicationController
  rescue_from(ArgumentError) { |e| render plain: e.message }

  def named_ok
    response.status = 201
    render plain: "x", status: :ok
  end

  def named_nil
    response.status = 201
    render plain: "x", status: nil
  end

  def named_200
    response.status = 201
    render json: { a: 1 }, status: 200
  end

  def rescued
    response.status = 201
    raise ArgumentError, "bad"
  end

  def body
    response.status = 202
    render body: "x"
  end

  def int
    response.status = 201
    render plain: "x"
  end

  def sym
    response.status = :accepted
    render plain: "x"
  end

  def own
    self.status = 404
    render json: { a: 1 }
  end

  def named
    response.status = 201
    render plain: "x", status: :bad_request
  end

  def read
    response.status = 202
    render plain: response.status.to_s
  end

  def plain
    render plain: response.status.to_s
  end

  def headed
    response.status = 201
    head :no_content
  end

  def sent
    response.status = 201
    redirect_to "/"
  end

  def html
    response.status = 503
    render html: "<p>x</p>".html_safe
  end

  def kept
    response.status = 200
    render plain: "x"
  end
end
"####;

const CASES: &str = r####"require "test_helper"

class StatusesControllerTest < ActionDispatch::IntegrationTest
  test "named_ok" do
    get "/named_ok"
    assert_equal 200, response.status
    assert_equal %q(x), response.body
  end

  test "named_nil" do
    get "/named_nil"
    assert_equal 201, response.status
    assert_equal %q(x), response.body
  end

  test "named_200" do
    get "/named_200"
    assert_equal 200, response.status
    assert_equal %q({"a":1}), response.body
  end

  test "rescued" do
    get "/rescued"
    assert_equal 201, response.status
    assert_equal %q(bad), response.body
  end

  test "body" do
    get "/body"
    assert_equal 202, response.status
    assert_equal %q(x), response.body
  end

  test "int" do
    get "/int"
    assert_equal 201, response.status
    assert_equal %q(x), response.body
  end

  test "sym" do
    get "/sym"
    assert_equal 202, response.status
    assert_equal %q(x), response.body
  end

  test "own" do
    get "/own"
    assert_equal 404, response.status
    assert_equal %q({"a":1}), response.body
  end

  test "named" do
    get "/named"
    assert_equal 400, response.status
    assert_equal %q(x), response.body
  end

  test "read" do
    get "/read"
    assert_equal 202, response.status
    assert_equal %q(202), response.body
  end

  test "plain" do
    get "/plain"
    assert_equal 200, response.status
    assert_equal %q(200), response.body
  end

  test "headed" do
    get "/headed"
    assert_equal 204, response.status
    assert_equal %q(), response.body
  end

  test "sent" do
    get "/sent"
    assert_equal 302, response.status
  end

  test "html" do
    get "/html"
    assert_equal 503, response.status
    assert_equal %q(<p>x</p>), response.body
  end

  test "kept" do
    get "/kept"
    assert_equal 200, response.status
    assert_equal %q(x), response.body
  end
end
"####;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/controllers/statuses_controller.rb", CONTROLLER)
        .write(TEST, CASES)
}
