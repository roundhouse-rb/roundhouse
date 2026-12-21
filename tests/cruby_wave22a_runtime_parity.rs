//! Wave 22a CRuby runtime & test harness parity regressions (`--target ruby`).
//!
//! Covers:
//! 1. Time zone preservation across `in_time_zone`, `TimeZone#local`, `Date#in_time_zone`,
//!    `beginning_of_day`, `end_of_day`, `tomorrow`, `yesterday`, `change`, and UTC
//!    formatting in `Arel::Nodes.quote_scalar` / `Connection#quote`.
//! 2. `ActiveStorage::Blob` (and `Attachment`) persisted-row value equality (`==`, `eql?`, `hash`).
//! 3. `ActionText::Content#to_html` / `Fragment#to_html` outer whitespace stripping and
//!    `ActionText::Content#to_plain_text` inter-element newline normalization.
//! 4. `ActionController::CookieJar#[]` returning `nil` for absent or deleted cookies
//!    while keeping `raw(key)` returning `""`.
//! 5. `sql.active_record` notifications tagging model loads with `"<Model> Load"`.
//! 6. Non-colliding response body read when a controller defines a private `def body` helper.
//! 7. `Rails::AppPath` Pathname compatibility helpers (`file?`, `directory?`, `read`, `basename`, etc.).
//! 8. `capture_turbo_stream_broadcasts` carrying extra `<turbo-stream>` attributes
//!    (such as `targets="..."` with HTML-escaped selectors) while preserving delta slicing.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const WAVE22A_CONTROLLER: &str = r##"class Wave22aController < ApplicationController
  skip_forgery_protection

  def show
    cookies[:present] = "yes"
    cookies.delete(:cleared)
    render plain: "ok"
  end

  def submit
    parsed = body
    render json: { received: parsed["action"], ok: true }
  end

  private

  def body
    JSON.parse(request.raw_post)
  end
end
"##;

const WAVE22A_TEST: &str = r##"require "test_helper"

class Wave22aParityTest < ActionDispatch::IntegrationTest
  test "time zone calendar arithmetic preserves receiver zone and quote_scalar uses UTC" do
    zone = ActiveSupport::TimeZone["America/Sao_Paulo"]
    local = zone.local(2026, 11, 14, 10, 30, 0)
    assert_equal(-10_800, local.utc_offset)

    eod = local.end_of_day
    assert_equal(-10_800, eod.utc_offset)
    assert_equal [2026, 11, 14, 23, 59, 59], [eod.year, eod.month, eod.day, eod.hour, eod.min, eod.sec]
    assert_equal Time.utc(2026, 11, 15, 2, 59, 59).to_i, eod.to_i

    bod = local.beginning_of_day
    assert_equal(-10_800, bod.utc_offset)
    assert_equal Time.utc(2026, 11, 14, 3, 0, 0).to_i, bod.to_i

    tom = local.tomorrow.change(hour: 9, min: 0)
    assert_equal(-10_800, tom.utc_offset)
    assert_equal [2026, 11, 15, 9, 0, 0], [tom.year, tom.month, tom.day, tom.hour, tom.min, tom.sec]
    assert_equal Time.utc(2026, 11, 15, 12, 0, 0).to_i, tom.to_i

    d = Date.new(2026, 11, 15)
    midnight = d.in_time_zone("America/Sao_Paulo")
    assert_equal(-10_800, midnight.utc_offset)
    assert_equal Time.utc(2026, 11, 15, 3, 0, 0).to_i, midnight.to_i
    assert_equal d, d.in_time_zone(nil)

    quoted = ActiveRecord::Base.connection.quote(midnight)
    assert_equal "'2026-11-15 03:00:00.000000'", quoted
  end

  test "ActiveStorage::Blob equality compares persisted row id" do
    b1 = ActiveStorage::Blob.create_and_upload!(
      io: StringIO.new("hello"),
      filename: "hello.txt",
      content_type: "text/plain"
    )
    b2 = ActiveStorage::Blob.find(b1.id)
    assert_equal b1, b2
    assert_equal b1.hash, b2.hash
    assert_equal 1, [b1, b2].uniq.size
  end

  test "ActionText::Content strips outer whitespace in to_html and normalizes inter-element newlines in to_plain_text" do
    list_content = ActionText::Content.new("<p>Veja a spec</p>\n<ul>\n<li>um</li>\n<li>dois</li>\n</ul>\n")
    assert_equal "<p>Veja a spec</p>\n<ul>\n<li>um</li>\n<li>dois</li>\n</ul>", list_content.to_html
    assert_equal "Veja a spec\n\n• um\n• dois", list_content.to_plain_text

    att_content = ActionText::Content.new("<p>Resultado: tudo certo.</p>\n<action-text-attachment caption=\"evidencia.png\"></action-text-attachment>\n")
    assert_equal "Resultado: tudo certo.\n\nevidencia.png", att_content.to_plain_text
  end

  test "CookieJar#[] returns nil for absent or deleted cookies and controller def body does not shadow response body" do
    cookies[:cleared] = "old"
    get "/wave22a"
    assert_response :success
    assert_equal "yes", response.cookies[:present]
    assert_nil response.cookies[:absent]
    assert_nil response.cookies[:cleared]

    post "/wave22a/submit",
      params: { action: "approve" }.to_json,
      headers: { "Content-Type" => "application/json" }
    assert_response :success
    parsed = response.parsed_body
    assert_equal "approve", parsed["received"]
    assert_equal true, parsed["ok"]
  end

  test "sql.active_record tags model loads with Model Load and AppPath supports Pathname file checks" do
    Article.create!(title: "Tagged", body: "Long enough body text for validation")
    names = []
    ActiveSupport::Notifications.subscribed(->(_n, _s, _f, _id, payload) { names << payload[:name] }, "sql.active_record") do
      Article.where(title: "Tagged").to_a
    end
    assert_includes names, "Article Load"

    boot_path = Rails.root.join("boot.rb")
    assert boot_path.file?
    assert !boot_path.directory?
    assert boot_path.size > 0
    assert_equal "boot.rb", boot_path.basename.to_s
    assert_equal ".rb", boot_path.extname
    assert boot_path.read.include?("require")
  end

  test "TurboStreamElement exposes unescaped extra attributes like targets on captured broadcasts" do
    stream = "wave22a:live"
    Broadcasts.record(
      action: :reload,
      stream: stream,
      target: "",
      html: "",
      attributes: %( targets="#loop_flow:has([data-step=&#39;1&#39;])")
    )
    streams = capture_turbo_stream_broadcasts(stream)
    assert_equal 1, streams.size
    assert_equal "reload", streams.first["action"]
    assert_nil streams.first["target"]
    assert_equal "#loop_flow:has([data-step='1'])", streams.first["targets"]
  end
end
"##;

#[test]
fn cruby_wave22a_runtime_parity() {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\", force: :cascade do |t|\n",
            "  create_table \"active_storage_blobs\", force: :cascade do |t|\n    t.string \"key\", null: false\n    t.string \"filename\", null: false\n    t.string \"content_type\"\n    t.text \"metadata\"\n    t.string \"service_name\", null: false\n    t.bigint \"byte_size\", null: false\n    t.string \"checksum\"\n    t.datetime \"created_at\", null: false\n  end\n\n  create_table \"articles\", force: :cascade do |t|\n",
        )
        .write("app/controllers/wave22a_controller.rb", WAVE22A_CONTROLLER)
        .write("test/models/wave22a_parity_test.rb", WAVE22A_TEST)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave22a\", to: \"wave22a#show\"\n  post \"/wave22a/submit\", to: \"wave22a#submit\"\n",
        )
        .run_test("test/models/wave22a_parity_test.rb")
        .assert_passes();
}
