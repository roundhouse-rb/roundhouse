//! The type, name and status of `send_data` and `send_file`. The answers are Rails 8.1.4.1's. Shared with the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/sents_controller_test.rb";

const ROUTES: &str = r####"  root "articles#index"
  get "/d_csv", to: "sents#d_csv"
  get "/d_headed", to: "sents#d_headed"
  get "/d_nil_type", to: "sents#d_nil_type"
  get "/d_json", to: "sents#d_json"
  get "/d_up", to: "sents#d_up"
  get "/d_unknown", to: "sents#d_unknown"
  get "/d_type", to: "sents#d_type"
  get "/d_sym", to: "sents#d_sym"
  get "/d_ct", to: "sents#d_ct"
  get "/d_inline", to: "sents#d_inline"
  get "/d_dnil", to: "sents#d_dnil"
  get "/d_status", to: "sents#d_status"
  get "/d_short", to: "sents#d_short"
  get "/f_css", to: "sents#f_css"
  get "/f_ct", to: "sents#f_ct"
  get "/f_dnil", to: "sents#f_dnil"
  get "/f_name", to: "sents#f_name"
  get "/f_str", to: "sents#f_str"
  get "/f_status", to: "sents#f_status"
"####;

const CONTROLLER: &str = r####"class SentsController < ApplicationController
  def d_headed
    response.headers["Content-Type"] = "text/csv"
    send_data "a", filename: "a.png"
  end

  def d_nil_type
    send_data "a", filename: "x.png", type: nil
  rescue ArgumentError => e
    render plain: e.message
  end

  def d_csv
    send_data "a,b", filename: "x.csv"
  end

  def d_json
    send_data "{}", filename: "x.json"
  end

  def d_up
    send_data "a", filename: "X.CSV"
  end

  def d_unknown
    send_data "a", filename: "x.zzz"
  end

  def d_type
    send_data "a", filename: "x.csv", type: "text/plain"
  end

  def d_sym
    send_data "a", filename: "x.bin", type: :csv
  end

  def d_ct
    send_data "a", filename: "x.zip", content_type: "application/zip"
  end

  def d_inline
    send_data "a", type: "image/png", disposition: :inline
  end

  def d_dnil
    send_data "a", filename: "x.txt", disposition: nil
  end

  def d_status
    send_data "a", filename: "x.txt", status: :created
  end

  def d_short
    filename = "v.csv"
    send_data("a", filename:)
  end

  def f_css
    send_file Rails.root.join("lib/sent/a.css")
  end

  def f_ct
    send_file Rails.root.join("lib/sent/a.css"), content_type: "image/svg+xml", disposition: :inline
  end

  def f_dnil
    send_file Rails.root.join("lib/sent/a.css"), disposition: nil
  end

  def f_name
    send_file Rails.root.join("lib/sent/a.css"), filename: "b.csv"
  end

  def f_str
    send_file(Rails.root.join("lib/sent/a.css").to_s, type: "text/plain", disposition: "inline")
  end

  def f_status
    send_file Rails.root.join("lib/sent/a.css"), status: 202
  end
end
"####;

const CASES: &str = r####"require "test_helper"

class SentsControllerTest < ActionDispatch::IntegrationTest
  test "d_headed" do
    get "/d_headed"
    assert_equal %q([200, "image/png", "attachment; filename=\"a.png\"; filename*=UTF-8''a.png", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_nil_type" do
    get "/d_nil_type"
    assert_equal ":type option required", response.body
  end

  test "d_csv" do
    get "/d_csv"
    assert_equal %q([200, "text/csv", "attachment; filename=\"x.csv\"; filename*=UTF-8''x.csv", "a,b"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_json" do
    get "/d_json"
    assert_equal %q([200, "application/json", "attachment; filename=\"x.json\"; filename*=UTF-8''x.json", "{}"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_up" do
    get "/d_up"
    assert_equal %q([200, "text/csv", "attachment; filename=\"X.CSV\"; filename*=UTF-8''X.CSV", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_unknown" do
    get "/d_unknown"
    assert_equal %q([200, "application/octet-stream", "attachment; filename=\"x.zzz\"; filename*=UTF-8''x.zzz", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_type" do
    get "/d_type"
    assert_equal %q([200, "text/plain", "attachment; filename=\"x.csv\"; filename*=UTF-8''x.csv", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_sym" do
    get "/d_sym"
    assert_equal %q([200, "text/csv", "attachment; filename=\"x.bin\"; filename*=UTF-8''x.bin", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_ct" do
    get "/d_ct"
    assert_equal %q([200, "application/zip", "attachment; filename=\"x.zip\"; filename*=UTF-8''x.zip", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_inline" do
    get "/d_inline"
    assert_equal %q([200, "image/png", "inline", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_dnil" do
    get "/d_dnil"
    assert_equal %q([200, "text/plain", nil, "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_status" do
    get "/d_status"
    assert_equal %q([201, "text/plain", "attachment; filename=\"x.txt\"; filename*=UTF-8''x.txt", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "d_short" do
    get "/d_short"
    assert_equal %q([200, "text/csv", "attachment; filename=\"v.csv\"; filename*=UTF-8''v.csv", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "f_css" do
    get "/f_css"
    assert_equal %q([200, "text/css", "attachment; filename=\"a.css\"; filename*=UTF-8''a.css", "xcss\n"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "f_ct" do
    get "/f_ct"
    assert_equal %q([200, "image/svg+xml", "inline; filename=\"a.css\"; filename*=UTF-8''a.css", "xcss\n"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "f_dnil" do
    get "/f_dnil"
    assert_equal %q([200, "text/css", nil, "xcss\n"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "f_name" do
    get "/f_name"
    assert_equal %q([200, "text/csv", "attachment; filename=\"b.csv\"; filename*=UTF-8''b.csv", "xcss\n"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "f_str" do
    get "/f_str"
    assert_equal %q([200, "text/plain", "inline; filename=\"a.css\"; filename*=UTF-8''a.css", "xcss\n"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "f_status" do
    get "/f_status"
    assert_equal %q([202, "text/css", "attachment; filename=\"a.css\"; filename*=UTF-8''a.css", "xcss\n"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end
end
"####;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/controllers/sents_controller.rb", CONTROLLER)
        .write("lib/sent/a.css", "xcss\n")
        .write(TEST, CASES)
}
