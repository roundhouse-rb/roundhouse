//! A controller's own `params` named by Symbols: a request's Hash holds Strings. The answers are Rails 8.1.4.1's. Shared with
//! the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/keys_controller_test.rb";

const ROUTES: &str = r####"  root "articles#index"
  get "/sliced", to: "keys#sliced"
  get "/sliced_permit", to: "keys#sliced_permit"
  get "/sliced_read", to: "keys#sliced_read"
  get "/excepted", to: "keys#excepted"
  get "/nested", to: "keys#nested"
  get "/splatted", to: "keys#splatted"
  get "/merged", to: "keys#merged"
  get "/merged_first", to: "keys#merged_first"
  get "/valued", to: "keys#valued"
  get "/the_action", to: "keys#the_action"
  get "/the_controller", to: "keys#the_controller"
  get "/fetched", to: "keys#fetched"
  get "/compared", to: "keys#compared"
"####;

const CONTROLLER: &str = r####"class KeysController < ApplicationController
  def sliced
    render plain: params.slice(:a, :z).to_unsafe_h.inspect
  end

  def sliced_permit
    render plain: params.slice(:a).permit(:a).to_h.keys.inspect
  end

  def sliced_read
    render plain: params.slice(:a)[:a].inspect
  end

  def excepted
    render plain: params.except(:a).key?(:a).inspect
  end

  def nested
    render plain: params[:b].except(:c).keys.inspect
  end

  def splatted
    render plain: params.slice(*%i[a l]).keys.inspect
  end

  def merged
    render plain: params.slice(:a, :page).merge(page: 2).to_unsafe_h.keys.inspect
  end

  def merged_first
    render plain: params.merge(z: 1).slice(:z).to_unsafe_h.values.inspect
  end

  def valued
    render plain: params.values_at(:a, :nope).inspect
  end

  def the_action
    render plain: params[:action].inspect
  end

  def the_controller
    render plain: params[:controller].inspect
  end

  def fetched
    render plain: params.fetch(:action).inspect
  end

  def compared
    render plain: (params[:action] == "compared").inspect
  end
end
"####;

const CASES: &str = r####"require "test_helper"

class KeysControllerTest < ActionDispatch::IntegrationTest
  test "sliced" do
    get "/sliced?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q({"a" => "1"}), response.body
  end

  test "sliced_permit" do
    get "/sliced_permit?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q(["a"]), response.body
  end

  test "sliced_read" do
    get "/sliced_read?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q("1"), response.body
  end

  test "excepted" do
    get "/excepted?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q(false), response.body
  end

  test "nested" do
    get "/nested?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q(["d"]), response.body
  end

  test "splatted" do
    get "/splatted?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q(["a", "l"]), response.body
  end

  test "merged" do
    get "/merged?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q(["a", "page"]), response.body
  end

  test "merged_first" do
    get "/merged_first?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q([1]), response.body
  end

  test "valued" do
    get "/valued?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q(["1", nil]), response.body
  end

  test "the_action" do
    get "/the_action?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q("the_action"), response.body
  end

  test "the_controller" do
    get "/the_controller?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q("keys"), response.body
  end

  test "fetched" do
    get "/fetched?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q("fetched"), response.body
  end

  test "compared" do
    get "/compared?a=1&b[c]=2&b[d]=3&l[]=x&page=1"
    assert_equal %q(true), response.body
  end
end
"####;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/controllers/keys_controller.rb", CONTROLLER)
        .write(TEST, CASES)
}
