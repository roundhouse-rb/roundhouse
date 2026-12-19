//! Regression coverage for four ActionView / ActionController / Turbo fixes:
//!   1. `check_box_tag` and `radio_button_tag` inside `app/helpers/*` modules
//!      (`ActionView::ViewHelpers.check_box_tag` / `radio_button_tag`, marked html-safe on CRuby)
//!   2. Dynamic `send(type, ...)` in ERB views (`Views::*` extending
//!      `ActionView::ViewDynamicDispatch`) rendering unescaped `<input>` markup
//!   3. `ApplicationController.helpers` (both direct `.helpers.app_helper(...)`
//!      and stored reference `h = ApplicationController.helpers; h.app_helper(...)`)
//!   4. `Turbo::StreamsChannel.broadcast_action_to` / `broadcast_action_later_to`
//!      (with `targets:`) and `broadcast_render_to` / `broadcast_render_later_to`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn view_check_box_tag_controller_helpers_proxy_and_turbo_broadcast() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
  end
end
"#;

    let routes = r#"Rails.application.routes.draw do
  get "/picks", to: "picks#show"
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";
    let board_rb = r##"class Board < ApplicationRecord
  def notify_reload
    Turbo::StreamsChannel.broadcast_action_later_to [self, :page], action: :reload, targets: "#now, #flow"
    Turbo::StreamsChannel.broadcast_render_later_to [self, :page], partial: "boards/signal", locals: { board: self }
  end
end
"##;

    let duration_helper_rb = r##"module DurationHelper
  def step_duration(seconds)
    "#{seconds}s"
  end
end
"##;

    let inbox_helper_rb = r##"module InboxHelper
  def batch_pick_box(id)
    tag.label(class: "pick") do
      safe_join([
        check_box_tag("picks[]", id, true, id: "pick_#{id}", data: { card: id }, aria: { label: "Pick #{id}" }),
        tag.span("item #{id}")
      ])
    end
  end
end
"##;

    let formatter_rb = r#"class Formatter
  def self.direct(seconds)
    ApplicationController.helpers.step_duration(seconds)
  end

  def self.via_proxy(seconds)
    helpers = ApplicationController.helpers
    helpers.step_duration(seconds)
  end
end
"#;

    let picks_controller_rb = r#"class PicksController < ApplicationController
  def show
    @board = Board.first
    @types = [:check_box_tag, :radio_button_tag]
  end
end
"#;

    let show_erb = r#"<div class="picks">
  <%= batch_pick_box(@board.id) %>
  <% @types.each do |kind| %>
    <%= send(kind, "choice", "opt1", kind == :check_box_tag, id: "choice_#{kind}", data: { target: "box" }) %>
  <% end %>
</div>
"#;

    let probe = r##"
require "stringio"
b = Board.create!(name: "Engenharia")

# 1 & 2. Helper check_box_tag + dynamic view send(:check_box_tag / :radio_button_tag)
status, _headers, body_enum = Main.run_rack({
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/picks",
  "QUERY_STRING" => "",
  "HTTP_HOST" => "127.0.0.1:3000",
  "rack.url_scheme" => "http",
  "rack.input" => StringIO.new(""),
})
html = +""
body_enum.each { |chunk| html << chunk.to_s }
raise "expected 200, got #{status}: #{html}" unless status == 200
raise "escaped input in #{html}" if html.include?("&lt;input")
raise "missing helper checkbox: #{html}" unless html.include?(%(<input type="checkbox" name="picks[]" id="pick_#{b.id}" value="#{b.id}"))
raise "missing helper checkbox attrs: #{html}" unless html.include?('checked="checked"') && html.include?(%(data-card="#{b.id}")) && html.include?(%(aria-label="Pick #{b.id}"))
raise "missing dynamic checkbox: #{html}" unless html.include?('<input type="checkbox" name="choice" id="choice_check_box_tag" value="opt1"')
raise "missing dynamic radio: #{html}" unless html.include?('<input type="radio" name="choice" id="choice_radio_button_tag" value="opt1"')

# 3. ApplicationController.helpers (direct and saved proxy reference)
raise "expected 45s direct, got #{Formatter.direct(45).inspect}" unless Formatter.direct(45) == "45s"
raise "expected 90s proxy, got #{Formatter.via_proxy(90).inspect}" unless Formatter.via_proxy(90) == "90s"

# 4. Turbo::StreamsChannel.broadcast_action_later_to & broadcast_render_later_to
Broadcasts.reset_log!
b.notify_reload
log = Broadcasts.log
raise "expected 2 broadcasts, got #{log.inspect}" unless log.size == 2
raise "expected reload action, got #{log[0].inspect}" unless log[0][:action] == :reload && log[0][:stream] == "#{b.to_gid_param}:page" && log[0][:attributes].include?('targets="#now, #flow"')
frag = Broadcasts.render_fragment(action: log[0][:action], target: log[0][:target], html: log[0][:html], attributes: log[0][:attributes])
raise "unexpected reload fragment: #{frag}" unless frag == '<turbo-stream targets="#now, #flow" action="reload"><template></template></turbo-stream>'
raise "expected render broadcast, got #{log[1].inspect}" unless log[1][:action] == :render && log[1][:stream] == "#{b.to_gid_param}:page"

puts "ALL_OK"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/board.rb", board_rb)
        .write("app/models/formatter.rb", formatter_rb)
        .write("app/helpers/duration_helper.rb", duration_helper_rb)
        .write("app/helpers/inbox_helper.rb", inbox_helper_rb)
        .write("app/controllers/picks_controller.rb", picks_controller_rb)
        .write("app/views/picks/show.html.erb", show_erb)
        .run_ruby(probe);

    run.assert_passes();
    assert!(
        run.stdout.contains("ALL_OK"),
        "expected ALL_OK:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
