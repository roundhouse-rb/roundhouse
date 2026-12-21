//! Regression coverage for three ActionText / ActionView / RouteHelpers fixes:
//!   1. `ActionText::ContentHelper#sanitizer_allowed_tags` and
//!      `#sanitizer_allowed_attributes` instance methods (used by scrubbers doing
//!      `Class.new { include ActionText::ContentHelper }.new`)
//!   2. Inline `link_to` in expression/ternary position
//!      (`<%= stop.loop ? link_to(body, loop_path(stop.loop), ...) : tag.span(body, ...) %>`)
//!      marked html-safe so outer `<%= ... %>` does not escape the `<a>` tag
//!   3. CRuby `RouteHelpers.*_path(record)` coercing untyped `ActiveRecord::Base`
//!      arguments (such as a `Data.define` field) via `to_param` instead of
//!      interpolating `#<Model:0x...>`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn action_text_sanitizer_allowed_link_to_ternary_and_route_record_param() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "loops", force: :cascade do |t|
    t.string "title", null: false
  end
end
"#;

    let routes = r#"Rails.application.routes.draw do
  resources :loops, only: [:show]
  get "/trail", to: "trails#show"
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";
    let loop_rb = "class Loop < ApplicationRecord\nend\n";
    let loops_controller_rb = "class LoopsController < ApplicationController\n  def show\n    head :ok\n  end\nend\n";

    let trail_stop_rb = r#"class TrailStop
  Stop = Data.define(:loop, :count)

  def self.for(loop_rec)
    [ Stop.new(loop: loop_rec, count: 3), Stop.new(loop: nil, count: 1) ]
  end
end
"#;

    let trails_controller_rb = r#"class TrailsController < ApplicationController
  def show
    @stops = TrailStop.for(Loop.first)
  end
end
"#;

    let show_erb = r#"<ol class="trail">
  <% @stops.each do |stop| %>
    <% body = %(<span class="stop-name">#{stop.loop&.title || "Sem loop"}</span><span class="stop-count">#{stop.count}</span>).html_safe %>
    <li>
      <%= stop.loop ? link_to(body, loop_path(stop.loop), class: "stop-link") : content_tag(:span, body, class: "stop-link") %>
    </li>
  <% end %>
</ol>
"#;

    let probe = r##"
require "stringio"

# 1. ActionText::ContentHelper instance methods sanitizer_allowed_tags / sanitizer_allowed_attributes
helper = Class.new { include ActionText::ContentHelper }.new
tags = helper.sanitizer_allowed_tags
attrs = helper.sanitizer_allowed_attributes
raise "expected Array tags including p/a, got #{tags.inspect}" unless tags.is_a?(Array) && tags.include?("p") && tags.include?("a")
raise "expected Array attrs including href/class, got #{attrs.inspect}" unless attrs.is_a?(Array) && attrs.include?("href")

# 2 & 3. Ternary link_to / tag.span with untyped Data.define Loop record in loop_path(stop.loop)
l = Loop.create!(title: "Loop Engenharia")
status, _headers, body_enum = Main.run_rack({
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/trail",
  "QUERY_STRING" => "",
  "HTTP_HOST" => "127.0.0.1:3000",
  "rack.url_scheme" => "http",
  "rack.input" => StringIO.new(""),
})
html = +""
body_enum.each { |chunk| html << chunk.to_s }
raise "expected 200, got #{status}: #{html}" unless status == 200
raise "escaped <a> or <span> leak: #{html}" if html.include?("&lt;a") || html.include?("&lt;span")
raise "raw Object#to_s in href: #{html}" if html.include?("#&lt;Loop:") || html.include?("#<Loop:")
raise "missing /loops/#{l.id} link: #{html}" unless html.include?(%(href="/loops/#{l.id}"))
raise "missing Loop Engenharia span inside link: #{html}" unless html.include?('<span class="stop-name">Loop Engenharia</span>')
raise "missing Sem loop span: #{html}" unless html.include?('<span class="stop-name">Sem loop</span>')

# Also verify unsaved record raises ActionController::UrlGenerationError
raised = false
begin
  RouteHelpers.loop_path(Loop.new)
rescue ActionController::UrlGenerationError
  raised = true
end
raise "expected UrlGenerationError for unsaved Loop" unless raised

puts "ALL_OK"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/loop.rb", loop_rb)
        .write("app/models/trail_stop.rb", trail_stop_rb)
        .write("app/controllers/loops_controller.rb", loops_controller_rb)
        .write("app/controllers/trails_controller.rb", trails_controller_rb)
        .write("app/views/trails/show.html.erb", show_erb)
        .run_ruby(probe);

    run.assert_passes();
    assert!(
        run.stdout.contains("ALL_OK"),
        "expected ALL_OK:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
