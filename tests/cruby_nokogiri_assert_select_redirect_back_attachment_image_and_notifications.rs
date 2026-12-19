//! CRuby parity fixes for:
//! 1. Nokogiri-backed `assert_select` / `assert_dom` and `NodeSet`-returning `css_select`
//!    (descendant scoping, `text:` + `count:` filtering, nested block scoping, attribute
//!    operators `^=` / `~=` / nested brackets, unquoted `?` substitutions, `@html_document`).
//! 2. `ActionController::Base#redirect_back` (with forwarded `**flash` kwargs and `allow_other_host:`).
//! 3. `ActionText::Attachment#image?`, `#audio?`, `#video?`, `#text?` (with blob content_type fallback).
//! 4. `ActiveRecord::Base#attribute_in_database` parsing temporal columns into zoned `Time`.
//! 5. `process_action.action_controller` instrumentation in both Rack dispatch and integration tests
//!    (`status`, `db_runtime`, `queries_count`, `view_runtime`, `Event#cpu_time` / `#gc_time`,
//!    `ActionController::Base#append_info_to_payload`), plus boot admission of
//!    `ActiveSupport::Notifications.subscribe` initializers targeting app/runtime constants.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const INIT_NOTIFICATIONS: &str = r#"
ActiveSupport::Notifications.subscribe("process_action.action_controller") do |event|
  RequestRecorder.record(event)
end
"#;

const REQUEST_RECORDER: &str = r##"class RequestRecorder
  def self.events
    @events ||= []
  end

  def self.clear!
    @events = []
  end

  def self.record(event)
    events << event
  end
end
"##;

const WIDGETS_CONTROLLER: &str = r##"class WidgetsController < ApplicationController
  def index
    @articles = Article.all.to_a
    @marker = "widgets_index"
  end

  def bounce
    back_to_index(notice: "Bounced back")
  end

  private

  def back_to_index(**flash)
    redirect_back fallback_location: "/widgets", **flash
  end

  def append_info_to_payload(payload)
    super
    payload[:widget_marker] = @marker if @marker
  end
end
"##;

const WIDGETS_INDEX_VIEW: &str = r#"<!DOCTYPE html>
<html>
  <head><title>Widgets Page</title></head>
  <body>
    <section id="col_1">
      <ul class="items">
        <li data-controller="frame-refresh modal">Alpha</li>
        <li>Beta</li>
      </ul>
      <form action="/widgets?tab=1">
        <textarea name="connector[credentials][key]">secret</textarea>
        <input type="hidden" value="option_a" />
      </form>
    </section>
    <section id="col_2">
      <button class="arrow">Move</button>
    </section>
  </body>
</html>
"#;

const ROUTES: &str = r#"Rails.application.routes.draw do
  root "articles#index"
  resources :articles do
    resources :comments
  end
  get "/widgets", to: "widgets#index"
  post "/widgets/bounce", to: "widgets#bounce"
end
"#;

const INTEGRATION_TEST: &str = r##"require "test_helper"

class WidgetsControllerTest < ActionDispatch::IntegrationTest
  test "nokogiri assert_select scoping, text+count filtering, operators, css_select NodeSet, and @html_document" do
    RequestRecorder.clear!
    get "/widgets"
    assert_response :success

    # Descendant scoping: .arrow exists in #col_2, NOT in #col_1.
    assert_select "section#col_1 .arrow", count: 0
    assert_select "section#col_2 .arrow", count: 1

    # Nested block scoping: inside #col_1 there is no .arrow.
    assert_select "section#col_1" do
      assert_select ".arrow", count: 0
      assert_select "ul.items > li", count: 2
      assert_select "ul.items > li", text: /Gamma/, count: 0
      assert_select "ul.items > li", text: "Alpha", count: 1
    end

    # Complex CSS attribute operators + nested brackets + quoted ? vs unquoted ?.
    assert_select "textarea[name='connector[credentials][key]']", "secret"
    assert_select "input[value^=option]", count: 1
    assert_select "li[data-controller~=frame-refresh]", text: "Alpha"
    assert_select "form[action='/widgets?tab=1']", count: 1
    assert_select "form[action=?]", "/widgets?tab=1", count: 1

    # css_select returns a Nokogiri::XML::NodeSet supporting #text.
    nodes = css_select("section#col_2 .arrow")
    assert_equal "Move", nodes.text.strip

    # @html_document override (used by lazy-frame test helpers).
    @html_document = Nokogiri::HTML5.parse("<html><body><div id='lazy'>Loaded Frame</div></body></html>")
    assert_select "#lazy", text: "Loaded Frame"

    # Boot-subscribed process_action.action_controller ran with append_info_to_payload and metrics.
    events = RequestRecorder.events.select { |e| e.payload[:controller] == "WidgetsController" }
    assert_equal 1, events.length
    ev = events.first
    assert_equal "index", ev.payload[:action]
    assert_equal 200, ev.payload[:status]
    assert_equal "widgets_index", ev.payload[:widget_marker]
    assert ev.payload[:db_runtime].is_a?(Float)
    assert ev.payload[:queries_count].is_a?(Integer)
    assert ev.payload[:view_runtime].is_a?(Float)
    assert ev.cpu_time.is_a?(Float)
    assert ev.gc_time.is_a?(Float)
  end

  test "redirect_back with forwarded kwargs and fallback/referer" do
    post "/widgets/bounce"
    assert_redirected_to "/widgets"

    post "/widgets/bounce", headers: { "Referer" => "http://www.example.com/articles" }
    assert_redirected_to "http://www.example.com/articles"
  end

  test "ActionText::Attachment predicates and attribute_in_database on temporal columns" do
    img = ActionText::Attachment.new({ "content-type" => "image/png" })
    assert img.image?
    assert_not img.audio?
    assert_not img.video?
    assert_not img.text?

    aud = ActionText::Attachment.new({ "content-type" => "audio/mpeg" })
    assert aud.audio?
    vid = ActionText::Attachment.new({ "content-type" => "video/mp4" })
    assert vid.video?
    txt = ActionText::Attachment.new({ "content-type" => "text/plain" })
    assert txt.text?

    article = Article.create!(title: "Timed", body: "A body that is long enough")
    article.reload
    in_db = article.attribute_in_database("created_at")
    assert in_db.is_a?(Time), "expected Time from attribute_in_database('created_at'), got #{in_db.class}"
    zoned = ActiveSupport.in_time_zone(in_db, "America/Sao_Paulo")
    assert zoned.is_a?(Time)
  end
end
"##;

#[test]
fn cruby_nokogiri_assert_select_redirect_back_attachment_image_and_notifications() {
    let run = emit_and_run::real_blog()
        .write("config/routes.rb", ROUTES)
        .write("config/initializers/request_recorder.rb", INIT_NOTIFICATIONS)
        .write("app/models/request_recorder.rb", REQUEST_RECORDER)
        .write("app/controllers/widgets_controller.rb", WIDGETS_CONTROLLER)
        .write("app/views/widgets/index.html.erb", WIDGETS_INDEX_VIEW)
        .write("test/controllers/widgets_controller_test.rb", INTEGRATION_TEST)
        .run_test("test/controllers/widgets_controller_test.rb");
    run.assert_passes();
}
