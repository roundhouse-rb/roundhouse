//! `respond_to` arms for the formats whose block answers by itself: csv, xml, pdf and the like. The answers are Rails
//! 8.1.4.1's. Shared with the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/formats_controller_test.rb";

const ROUTES: &str = r####"  root "articles#index"
  get "/formats/csv", to: "formats#csv"
  get "/formats/only", to: "formats#only"
  get "/formats/plain", to: "formats#plain"
  get "/formats/lines", to: "formats#lines"
  get "/formats/helped", to: "formats#helped"
  get "/formats/headed", to: "formats#headed"
  get "/formats/branch", to: "formats#branch"
  get "/formats/own_type", to: "formats#own_type"
  get "/formats/xml", to: "formats#xml"
  get "/formats/md", to: "formats#md"
  get "/formats/text", to: "formats#text"
  get "/formats/pdf", to: "formats#pdf"
  get "/formats/zip", to: "formats#zip"
  get "/formats/ics", to: "formats#ics"
  get "/formats/atom", to: "formats#atom"
  get "/formats/listed", to: "formats#listed"
"####;

const CONTROLLER: &str = r####"class FormatsController < ApplicationController
  def csv
    respond_to do |format|
      format.html { render html: "h" }
      format.csv { send_data "a,b", filename: "x.csv" }
    end
  end

  def only
    respond_to do |format|
      format.csv { send_data "a", filename: "x.csv" }
    end
  end

  def plain
    respond_to do |format|
      format.html { render html: "h" }
      format.csv { render plain: "a,b" }
    end
  end

  def lines
    respond_to do |format|
      format.html { render html: "h" }
      format.csv do
        data = "a"
        send_data data, filename: "x.csv"
      end
    end
  end

  def helped
    respond_to do |format|
      format.html { render html: "h" }
      format.csv { send_it }
    end
  end

  def headed
    respond_to do |format|
      format.html { render html: "h" }
      format.csv { head :ok }
    end
  end

  def branch
    respond_to do |format|
      format.html { render html: "h" }
      format.csv do
        if params[:none]
          head :not_found
        else
          render plain: "b"
        end
      end
    end
  end

  def own_type
    respond_to do |format|
      format.html { render html: "h" }
      format.csv { render plain: "a", content_type: "text/plain" }
    end
  end

  def xml
    respond_to do |format|
      format.html { render html: "h" }
      format.xml { render xml: "<a/>" }
    end
  end

  def md
    respond_to do |format|
      format.html { render html: "h" }
      format.md { render plain: "# a" }
    end
  end

  def text
    respond_to do |format|
      format.html { render html: "h" }
      format.text { render plain: "t" }
    end
  end

  def pdf
    respond_to do |format|
      format.html { render html: "h" }
      format.pdf { send_data "p", filename: "x.pdf", disposition: "inline" }
    end
  end

  def zip
    respond_to do |format|
      format.html { render html: "h" }
      format.zip { send_data "z", filename: "x.zip" }
    end
  end

  def ics
    respond_to do |format|
      format.html { render html: "h" }
      format.ics { render plain: "BEGIN" }
    end
  end

  def atom
    respond_to do |format|
      format.html { render html: "h" }
      format.atom { render plain: "at" }
    end
  end

  def listed
    respond_to do |format|
      format.html { render html: "h" }
      format.any(:xml, :csv) { render plain: "XC" }
    end
  end

  private

  def send_it
    send_data "a", filename: "x.csv"
  end
end
"####;

const CASES: &str = r####"require "test_helper"

class FormatsControllerTest < ActionDispatch::IntegrationTest
  test "csv" do
    get "/formats/csv.csv"
    assert_equal %q([200, "text/csv", "attachment; filename=\"x.csv\"; filename*=UTF-8''x.csv", "a,b"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "only" do
    get "/formats/only.csv"
    assert_equal %q([200, "text/csv", "attachment; filename=\"x.csv\"; filename*=UTF-8''x.csv", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "plain" do
    get "/formats/plain.csv"
    assert_equal %q([200, "text/csv; charset=utf-8", nil, "a,b"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "lines" do
    get "/formats/lines.csv"
    assert_equal %q([200, "text/csv", "attachment; filename=\"x.csv\"; filename*=UTF-8''x.csv", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "helped" do
    get "/formats/helped.csv"
    assert_equal %q([200, "text/csv", "attachment; filename=\"x.csv\"; filename*=UTF-8''x.csv", "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "headed" do
    get "/formats/headed.csv"
    assert_equal %q([200, "text/csv", nil, ""]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "branch" do
    get "/formats/branch.csv"
    assert_equal %q([200, "text/csv; charset=utf-8", nil, "b"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "own_type" do
    get "/formats/own_type.csv"
    assert_equal %q([200, "text/plain; charset=utf-8", nil, "a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "xml" do
    get "/formats/xml.xml"
    assert_equal %q([200, "application/xml; charset=utf-8", nil, "<a/>"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "md" do
    get "/formats/md.md"
    assert_equal %q([200, "text/markdown; charset=utf-8", nil, "# a"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "text" do
    get "/formats/text.text"
    assert_equal %q([200, "text/plain; charset=utf-8", nil, "t"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "pdf" do
    get "/formats/pdf.pdf"
    assert_equal %q([200, "application/pdf", "inline; filename=\"x.pdf\"; filename*=UTF-8''x.pdf", "p"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "zip" do
    get "/formats/zip.zip"
    assert_equal %q([200, "application/zip", "attachment; filename=\"x.zip\"; filename*=UTF-8''x.zip", "z"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "ics" do
    get "/formats/ics.ics"
    assert_equal %q([200, "text/calendar; charset=utf-8", nil, "BEGIN"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "atom" do
    get "/formats/atom.atom"
    assert_equal %q([200, "application/atom+xml; charset=utf-8", nil, "at"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "listed" do
    get "/formats/listed.xml"
    assert_equal %q([200, "application/xml; charset=utf-8", nil, "XC"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "branch_none" do
    get "/formats/branch.csv?none=1"
    assert_equal %q([404, "text/csv", nil, ""]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "html" do
    get "/formats/csv"
    assert_equal %q([200, "text/html; charset=utf-8", nil, "h"]), [response.status, response.headers["Content-Type"], response.headers["Content-Disposition"], response.body].inspect
  end

  test "not_acceptable" do
    get "/formats/only.html"
    assert_equal 406, response.status
  end
end
"####;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/controllers/formats_controller.rb", CONTROLLER)
        .write(TEST, CASES)
}
