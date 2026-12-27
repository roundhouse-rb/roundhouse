//! `url_for` in a controller. The answers are Rails 8.1.4.1's. Shared with the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/acts_controller_test.rb";

const ROUTES: &str = r####"  root "articles#index"
  get "/home", to: "acts#home", as: :home
  get "/acts/own", to: "acts#own"
  get "/acts/inner", to: "acts#inner"
  get "/acts/twice", to: "acts#twice"
  get "/acts/sent", to: "acts#sent"
  get "/acts/sym", to: "acts#sym"
  get "/acts/qry", to: "acts#qry"
  get "/acts/ctl", to: "acts#ctl"
  get "/acts/idd", to: "acts#idd"
  get "/acts/path_", to: "acts#path_"
  get "/acts/nopath", to: "acts#nopath"
  get "/acts/anch", to: "acts#anch"
  get "/acts/str", to: "acts#str"
  get "/acts/helper", to: "acts#helper"
  get "/acts/nested", to: "acts#nested"
  get "/acts/interp", to: "acts#interp"
  get "/acts/nilq", to: "acts#nilq"
  get "/acts/stat", to: "acts#stat"
  get "/acts/priv", to: "acts#priv"
"####;

const CONTROLLER: &str = r####"class ActsController < ApplicationController
  def inner
    render plain: url_for(action: :home, back: url_for(action: :home, only_path: true))
  end

  def twice
    render plain: url_for(action: :home, only_path: true, only_path: false)
  end

  def sent
    redirect_to({ action: :home, back: url_for(action: :home) }, notice: url_for(action: :home))
  end

  def own
    render plain: url_for(action: "home")
  end

  def sym
    render plain: url_for(action: :home)
  end

  def qry
    render plain: url_for(action: :home, a: 1, b: "x y")
  end

  def ctl
    render plain: url_for(controller: "acts", action: "home")
  end

  def idd
    render plain: url_for(controller: "articles", action: "show", id: 5)
  end

  def path_
    render plain: url_for(action: :home, only_path: true)
  end

  def nopath
    render plain: url_for(action: :home, only_path: false)
  end

  def anch
    render plain: url_for(action: :home, anchor: "top")
  end

  def str
    render plain: url_for("/x?a=1")
  end

  def helper
    render plain: url_for(home_path(sort: "a"))
  end

  def nested
    render plain: url_for(action: :home, f: { a: 1 }, l: [1, 2])
  end

  def interp
    render plain: "go #{url_for(action: :home)}!"
  end

  def nilq
    render plain: url_for(action: :home, a: nil)
  end

  def stat
    render plain: url_for(action: :home, status: "open")
  end

  def priv
    render plain: link
  end

  def home
    render plain: "home"
  end

  private

  def link
    url_for(action: :home, z: 1)
  end
end
"####;

const CASES: &str = r####"require "test_helper"

class ActsControllerTest < ActionDispatch::IntegrationTest
  test "inner" do
    get "/acts/inner"
    assert_equal 200, response.status
    assert_equal %q(http://www.example.com/home?back=%2Fhome), response.body
  end

  test "twice" do
    get "/acts/twice"
    assert_equal 200, response.status
    assert_equal %q(http://www.example.com/home), response.body
  end

  test "sent" do
    get "/acts/sent"
    assert_equal 302, response.status
    assert_equal %q(http://www.example.com/home?back=http%3A%2F%2Fwww.example.com%2Fhome), response.headers["Location"]
  end

  test "own" do
    get "/acts/own"
    assert_equal %q(http://www.example.com/home), response.body
  end

  test "sym" do
    get "/acts/sym"
    assert_equal %q(http://www.example.com/home), response.body
  end

  test "qry" do
    get "/acts/qry"
    assert_equal %q(http://www.example.com/home?a=1&b=x+y), response.body
  end

  test "ctl" do
    get "/acts/ctl"
    assert_equal %q(http://www.example.com/home), response.body
  end

  test "idd" do
    get "/acts/idd"
    assert_equal %q(http://www.example.com/articles/5), response.body
  end

  test "path_" do
    get "/acts/path_"
    assert_equal %q(/home), response.body
  end

  test "nopath" do
    get "/acts/nopath"
    assert_equal %q(http://www.example.com/home), response.body
  end

  test "anch" do
    get "/acts/anch"
    assert_equal %q(http://www.example.com/home#top), response.body
  end

  test "str" do
    get "/acts/str"
    assert_equal %q(/x?a=1), response.body
  end

  test "helper" do
    get "/acts/helper"
    assert_equal %q(/home?sort=a), response.body
  end

  test "nested" do
    get "/acts/nested"
    assert_equal %q(http://www.example.com/home?f%5Ba%5D=1&l%5B%5D=1&l%5B%5D=2), response.body
  end

  test "interp" do
    get "/acts/interp"
    assert_equal %q(go http://www.example.com/home!), response.body
  end

  test "nilq" do
    get "/acts/nilq"
    assert_equal %q(http://www.example.com/home), response.body
  end

  test "stat" do
    get "/acts/stat"
    assert_equal %q(http://www.example.com/home?status=open), response.body
  end

  test "priv" do
    get "/acts/priv"
    assert_equal %q(http://www.example.com/home?z=1), response.body
  end
end
"####;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/controllers/acts_controller.rb", CONTROLLER)
        .write(TEST, CASES)
}
