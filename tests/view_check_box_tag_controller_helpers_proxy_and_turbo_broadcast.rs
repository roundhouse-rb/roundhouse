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

    let duration_formatting_rb = r##"module DurationFormatting
  def duration_label(seconds)
    "#{seconds}s total"
  end
end
"##;

    let duration_helper_rb = r##"module DurationHelper
  include DurationFormatting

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

  def self.included_lib_via_proxy(seconds)
    helpers = ApplicationController.helpers
    helpers.duration_label(seconds)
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

    let signal_stream_erb = r#"<turbo-stream action="replace" target="board_signal"><template><span><%= board.name %></span></template></turbo-stream>
"#;
    let form_partial_erb = r#"<%= form_with url: "/picks", method: :post do %><span><%= board.name %></span><% end %>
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

# 1b. Trailing-options form check_box_tag("accept", "1", { disabled: true }) stays unchecked & disabled
trailing_cb = ActionView::ViewHelpers.check_box_tag("accept", "1", { disabled: true })
raise "trailing options should not check: #{trailing_cb}" if trailing_cb.include?('checked="checked"')
raise "trailing options missing disabled: #{trailing_cb}" unless trailing_cb.include?('disabled="disabled"')

# 3. ApplicationController.helpers (direct, saved proxy reference, and included lib module)
raise "expected 45s direct, got #{Formatter.direct(45).inspect}" unless Formatter.direct(45) == "45s"
raise "expected 90s proxy, got #{Formatter.via_proxy(90).inspect}" unless Formatter.via_proxy(90) == "90s"
raise "expected 15s total included lib proxy, got #{Formatter.included_lib_via_proxy(15).inspect}" unless Formatter.included_lib_via_proxy(15) == "15s total"

# 4. Turbo::StreamsChannel.broadcast_action_later_to, broadcast_render_later_to, broadcast_refresh_to
Broadcasts.reset_log!
b.notify_reload
log = Broadcasts.log
raise "expected 2 broadcasts, got #{log.inspect}" unless log.size == 2
raise "expected reload action, got #{log[0].inspect}" unless log[0][:action] == :reload && log[0][:stream] == "#{b.to_gid_param}:page" && log[0][:attributes].include?('targets="#now, #flow"')
frag = Broadcasts.render_fragment(action: log[0][:action], target: log[0][:target], html: log[0][:html], attributes: log[0][:attributes])
raise "unexpected reload fragment: #{frag}" unless frag == '<turbo-stream action="reload" targets="#now, #flow"><template></template></turbo-stream>'
raise "expected rendered replace broadcast from partial, got #{log[1].inspect}" unless log[1][:stream] == "#{b.to_gid_param}:page" && log[1][:payload] == %(<turbo-stream action="replace" target="board_signal"><template><span>Engenharia</span></template></turbo-stream>\n)

# 4b. Content precedence over html, record target DOM ID, attribute hash serialization, target escaping, refresh attributes, raw stream doc
Broadcasts.reset_log!
Turbo::StreamsChannel.broadcast_refresh_to("boards", request_id: "req-1")
Turbo::StreamsChannel.broadcast_action_to("boards", action: :replace, target: b, content: "new", html: "old", attributes: { method: :morph })
Turbo::StreamsChannel.broadcast_action_to("boards", action: :update, target: 'board"1', content: "ok")
Turbo::StreamsChannel.broadcast_action_to("boards", action: :remove, targets: ".stale")
raw_doc = '<turbo-stream action="append" target="items"><template><li>hi</li></template></turbo-stream>'
wire = []
prev_transport = Broadcasts::TRANSPORTS[0]
capture_transport = Object.new
capture_transport.define_singleton_method(:broadcast) { |stream, payload| wire << [stream, payload] }
Broadcasts.set_transport(capture_transport)
begin
  Turbo::StreamsChannel.broadcast_render_to("boards", html: raw_doc)
  Turbo::StreamsChannel.broadcast_render_to("boards", :page, html: raw_doc)
ensure
  Broadcasts.set_transport(prev_transport)
end
log2 = Broadcasts.log
raise "refresh missing request-id: #{log2[0].inspect}" unless log2[0][:attributes].include?('request-id="req-1"')
raise "content precedence / record target / attr hash failed: #{log2[1].inspect}" unless log2[1][:html] == "new" && log2[1][:target] == "board_#{b.id}" && log2[1][:attributes].include?('method="morph"')
raise "target escaping failed: #{log2[2].inspect}" unless log2[2][:target] == "board&quot;1"
rm_frag = Broadcasts.render_fragment(action: log2[3][:action], target: log2[3][:target], html: log2[3][:html], attributes: log2[3][:attributes])
raise "remove targets fragment failed: #{rm_frag}" unless rm_frag == '<turbo-stream action="remove" targets=".stale"></turbo-stream>'
raise "raw broadcast_render_to double-wrapped or variadic failed: #{wire.inspect}" unless wire == [["boards", raw_doc], ["boards:page", raw_doc]]

# 4c. Variadic broadcast_render_later_to + broadcast partial CSRF isolation during active request
Broadcasts.reset_log!
Turbo::StreamsChannel.broadcast_render_later_to("boards", :page, partial: "boards/signal", locals: { board: b })
raise "variadic broadcast_render_later_to failed: #{Broadcasts.log.inspect}" unless Broadcasts.log.size == 1 && Broadcasts.log[0][:stream] == "boards:page"

req_ctrl = PicksController.new
req_ctrl.session["_csrf_token"] = "secret-session-csrf"
ActionController::Current.controller = req_ctrl
Broadcasts.reset_log!
begin
  Turbo::StreamsChannel.broadcast_action_to("boards", action: :replace, target: "board_form", partial: "boards/form_partial", locals: { board: b })
  raise "controller not restored after broadcast partial" unless ActionController::Current.controller.equal?(req_ctrl)
  raise "broadcast flag leaked" if Thread.current[:view_broadcast_rendering]
  form_html = Broadcasts.log[0][:html]
  raise "broadcast partial leaked CSRF token: #{form_html}" if form_html.include?("authenticity_token")
  raise "broadcast partial missing body: #{form_html}" unless form_html.include?("Engenharia")
ensure
  ActionController::Current.controller = nil
end

puts "ALL_OK"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/board.rb", board_rb)
        .write("app/models/formatter.rb", formatter_rb)
        .write("lib/duration_formatting.rb", duration_formatting_rb)
        .write("app/helpers/duration_helper.rb", duration_helper_rb)
        .write("app/helpers/inbox_helper.rb", inbox_helper_rb)
        .write("app/controllers/picks_controller.rb", picks_controller_rb)
        .write("app/views/picks/show.html.erb", show_erb)
        .write("app/views/boards/_signal.turbo_stream.erb", signal_stream_erb)
        .write("app/views/boards/_form_partial.html.erb", form_partial_erb)
        .run_ruby(probe);

    run.assert_passes();
    assert!(
        run.stdout.contains("ALL_OK"),
        "expected ALL_OK:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
