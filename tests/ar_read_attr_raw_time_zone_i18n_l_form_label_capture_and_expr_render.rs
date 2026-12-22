//! Regression coverage for five ActionText / ActiveRecord / ActiveSupport /
//! ActionView fixes:
//!   1. `ActiveRecord::Base#read_attribute_before_type_cast` (including raw HTML
//!      `"body"` on `ActionText::RichText` before `ActionText::Content` wrapping)
//!   2. `render "partial", ...` inside expression/block positions
//!      (`<%= RequestTiming.span(:header) { render "shared/banner", ... } %>`)
//!   3. Block-form `form.label :field, for: "..." do ... end` inside macro-inlined
//!      `form_with`
//!   4. `capture do ... end` in expression/conditional assignment position
//!      (`<% tools = if @bar; capture do %>...<%= render ... %>...<% end; end %>`)
//!   5. `Time#in_time_zone` on dynamic `Time` values and `l(...)` / `localize(...)`
//!      in helper modules and views

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn ar_read_attr_raw_time_zone_i18n_l_form_label_capture_and_expr_render() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "cards", force: :cascade do |t|
    t.string "title", null: false
    t.datetime "created_at", null: false
  end

  create_table "action_text_rich_texts", force: :cascade do |t|
    t.string "name", null: false
    t.text "body"
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#;

    let routes = r#"Rails.application.routes.draw do
  get "/demo", to: "demos#show"
  post "/submit", to: "demos#create"
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";

    let card_rb = r#"class Card < ApplicationRecord
  has_rich_text :content
end
"#;

    let timing_rb = r#"module Timing
  def self.span(_name)
    yield
  end
end
"#;

    let loops_helper_rb = r##"module LoopsHelper
  ZONE = "America/Sao_Paulo".freeze

  def lead_moment(time)
    return "—" unless time
    l(time.in_time_zone(ZONE), format: "%d/%m %H:%M")
  end
end
"##;

    let demos_controller_rb = r#"class DemosController < ApplicationController
  def show
    @card = Card.first
    @bar = true
    @when = Time.utc(2026, 12, 18, 15, 30, 0)
  end

  def create
    head :ok
  end
end
"#;

    let banner_partial_erb = r#"<%# locals: (label:) %>
<div class="banner"><%= label %></div>
"#;

    let show_erb = r##"<div class="demo">
  <%= Timing.span(:header) { render "shared/banner", label: "PR #1" } %>
  <% tools = if @bar
       capture do %>
         <div class="tools"><%= render "shared/banner", label: "Filter" %></div>
       <% end
     end %>
  <%= tools %>
  <%= form_with url: "/submit", scope: :inbox do |form| %>
    <%= form.label :note, for: "custom_note" do %><span>O que falta</span><% end %>
    <%= form.text_area :note, id: "custom_note" %>
  <% end %>
  <span class="moment"><%= lead_moment(@when) %></span>
</div>
"##;

    let probe = r##"
require "stringio"
card = Card.create!(title: "Alpha", content: "<p>Hello <strong>world</strong></p>")
card = Card.find(card.id)

# 1. read_attribute_before_type_cast on ActionText::RichText and Card
raw_body = card.content.read_attribute_before_type_cast("body")
raise "expected String raw_body, got #{raw_body.class}: #{raw_body.inspect}" unless raw_body.is_a?(String) && raw_body.include?("<strong>world</strong>")
raw_created = card.read_attribute_before_type_cast("created_at")
raise "expected String raw_created, got #{raw_created.class}: #{raw_created.inspect}" unless raw_created.is_a?(String)

# 2-5. Render view exercising expr-position render, conditional capture, block form.label, Time#in_time_zone + l()
status, _headers, body_enum = Main.run_rack({
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/demo",
  "QUERY_STRING" => "",
  "HTTP_HOST" => "127.0.0.1:3000",
  "rack.url_scheme" => "http",
  "rack.input" => StringIO.new(""),
})
html = +""
body_enum.each { |chunk| html << chunk.to_s }
raise "expected 200, got #{status}: #{html}" unless status == 200
raise "escaped html leak in #{html}" if html.include?("&lt;div") || html.include?("&lt;label") || html.include?("&lt;span")
raise "missing span-wrapped banner: #{html}" unless html.include?('<div class="banner">PR #1</div>')
raise "missing captured tools + banner: #{html}" unless html.include?('<div class="tools"><div class="banner">Filter</div>')
raise "missing block form.label: #{html}" unless html.include?('<label for="custom_note"><span>O que falta</span></label>')
raise "missing localized moment: #{html}" unless html.include?('<span class="moment">18/12 12:30</span>')
# A dynamic Time's `in_time_zone` with no zone converts to the current one, not a NoMethodError.
raise "no-zone in_time_zone" unless Time.at(0).in_time_zone.to_i == 0
# An explicit nil keeps the Time as it is, as Rails' `in_time_zone(nil)` does.
t0 = Time.at(0)
raise "explicit-nil in_time_zone" unless t0.in_time_zone(nil).equal?(t0)

puts "ALL_OK"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/card.rb", card_rb)
        .write("app/models/timing.rb", timing_rb)
        .write("app/helpers/loops_helper.rb", loops_helper_rb)
        .write("app/controllers/demos_controller.rb", demos_controller_rb)
        .write("app/views/shared/_banner.html.erb", banner_partial_erb)
        .write("app/views/demos/show.html.erb", show_erb)
        .run_ruby(probe);

    run.assert_passes();
    assert!(
        run.stdout.contains("ALL_OK"),
        "expected ALL_OK:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
