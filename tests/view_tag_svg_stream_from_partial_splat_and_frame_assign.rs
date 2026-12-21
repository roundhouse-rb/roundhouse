//! Regression coverage for four view / helper / TagBuilder lowering fixes:
//!   1. SVG elements (`tag.svg`, `tag.circle`, `tag.text`, ...) and string/hyphenated
//!      attributes (`"stroke-width": 1.6`, `"text-anchor": "middle"`, `viewBox:`)
//!   2. `turbo_stream_from` with chained / non-model-named expressions
//!      (`row.loop.board, :loop_panel` and `row.container, :heartbeat`)
//!   3. `render "partial", **splat` forwarding a runtime locals Hash to a
//!      strict-locals partial (preserving header defaults)
//!   4. `turbo_frame_tag(...) do ... end` in assignment / expression position
//!      (`<% filter_fields = turbo_frame_tag(...) do %>...<% end %>`), marked
//!      html-safe so downstream `<%= filter[:fields] %>` renders unescaped

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn view_tag_svg_stream_from_partial_splat_and_frame_assign() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
  end

  create_table "worker_units", force: :cascade do |t|
    t.string "label", null: false
  end
end
"#;

    let routes = r#"Rails.application.routes.draw do
  get "/panel", to: "panels#show"
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";
    let board_rb = "class Board < ApplicationRecord\nend\n";
    let worker_unit_rb = "class WorkerUnit < ApplicationRecord\nend\n";

    let panel_row_rb = r#"class PanelRow
  LoopRef = Data.define(:board)
  attr_reader :loop, :container

  def initialize(board, container)
    @loop = LoopRef.new(board: board)
    @container = container
  end
end
"#;

    let icons_helper_rb = r##"module IconsHelper
  STATE_ICONS = {
    running: '<path d="M6 5v6l4-3z"/>'
  }.freeze

  def state_svg(state)
    tag.svg(STATE_ICONS.fetch(state).html_safe,
            class: ["map-node-icon", "is-#{state}"],
            viewBox: "0 0 16 16",
            fill: "none",
            stroke: "currentColor",
            "stroke-width": 1.6,
            "stroke-linecap": "round",
            aria: { hidden: true })
  end

  def twin_avatar_svg(initials, size: 32)
    tag.svg(viewBox: "0 0 64 64", width: size, height: size, class: "avatar", aria: { hidden: true }) do
      safe_join([
        tag.circle(cx: 32, cy: 32, r: 30, fill: "#1c1530"),
        tag.text(initials, x: 28, y: 42, "text-anchor": "middle", "font-size": 18, fill: "#ffffff")
      ])
    end
  end
end
"##;

    let panels_controller_rb = r#"class PanelsController < ApplicationController
  def show
    @row = PanelRow.new(Board.first, WorkerUnit.first)
    @more = { shown: 20, total: 50, ceiling: 100 }
  end
end
"#;

    let more_partial_erb = r#"<%# locals: (shown:, total:, label: "Mostrar mais", ceiling: nil) %>
<div class="list-more" data-ceiling="<%= ceiling %>"><%= label %>: <%= shown %>/<%= total %></div>
"#;

    let wrapper_partial_erb = r#"<%# locals: (filter:, more: nil) %>
<section class="list-wrapper">
  <%= filter.fetch(:fields) %>
  <%= render "lists/more", **more if more %>
</section>
"#;

    let show_erb = r#"<div class="panel">
  <%= state_svg(:running) %>
  <%= twin_avatar_svg("VC") %>
  <%= turbo_stream_from @row.loop.board, :loop_panel %>
  <%= turbo_stream_from @row.container, :heartbeat %>
  <% filter_fields = turbo_frame_tag("saved_view_filter_fields", src: "/filters", loading: :lazy, refresh: :morph) do %>
    <div role="status">Carregando filtros</div>
  <% end %>
  <%= render "lists/wrapper", filter: { fields: filter_fields }, more: @more %>
</div>
"#;

    let probe = r##"
require "stringio"
b = Board.create!(name: "Engenharia")
u = WorkerUnit.create!(label: "runner-1")

status, _headers, body_enum = Main.run_rack({
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/panel",
  "QUERY_STRING" => "",
  "HTTP_HOST" => "127.0.0.1:3000",
  "rack.url_scheme" => "http",
  "rack.input" => StringIO.new(""),
})
html = +""
body_enum.each { |chunk| html << chunk.to_s }
raise "expected 200, got #{status}: #{html}" unless status == 200

# 1. SVG tag builder helpers (unescaped inner path + circle + text + hyphenated attrs)
raise "missing state svg: #{html}" unless html.include?('<svg class="map-node-icon is-running" viewBox="0 0 16 16"')
raise "missing stroke-width: #{html}" unless html.include?('stroke-width="1.6"')
raise "escaped svg path: #{html}" if html.include?("&lt;path")
raise "missing svg path: #{html}" unless html.include?('<path d="M6 5v6l4-3z"/>')
raise "missing circle/text: #{html}" unless html.include?('<circle cx="32" cy="32" r="30" fill="#1c1530"></circle>')
raise "missing text-anchor: #{html}" unless html.include?('text-anchor="middle"') && html.include?(">VC</text>")

# 2. turbo_stream_from with chained board & non-model-named container
signed = html.scan(/signed-stream-name="([^"]+)"/).flatten
raise "expected 2 turbo streams, got #{signed.inspect}" unless signed.size == 2
names = signed.map { |s| Turbo::Streams::StreamName.verified(s) }
raise "expected board stream, got #{names.inspect}" unless names[0] == "#{b.to_gid_param}:loop_panel"
raise "expected worker_unit stream, got #{names.inspect}" unless names[1] == "#{u.to_gid_param}:heartbeat"

# 3. render "lists/more", **more with strict local defaults preserved
raise "missing list-more: #{html}" unless html.include?('<div class="list-more" data-ceiling="100">Mostrar mais: 20/50</div>')

# 4. filter_fields = turbo_frame_tag(...) do ... end rendered unescaped
raise "escaped turbo-frame: #{html}" if html.include?("&lt;turbo-frame")
frame_open = html[/<turbo-frame\b[^>]*>/]
raise "missing turbo-frame: #{html}" unless frame_open
for attr in ['id="saved_view_filter_fields"', 'src="/filters"', 'loading="lazy"', 'refresh="morph"']
  raise "missing #{attr} in #{frame_open}" unless frame_open.include?(attr)
end
raise "missing frame body: #{html}" unless html.include?('<div role="status">Carregando filtros</div>')

puts "ALL_OK"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/board.rb", board_rb)
        .write("app/models/worker_unit.rb", worker_unit_rb)
        .write("app/models/panel_row.rb", panel_row_rb)
        .write("app/helpers/icons_helper.rb", icons_helper_rb)
        .write("app/controllers/panels_controller.rb", panels_controller_rb)
        .write("app/views/lists/_more.html.erb", more_partial_erb)
        .write("app/views/lists/_wrapper.html.erb", wrapper_partial_erb)
        .write("app/views/panels/show.html.erb", show_erb)
        .run_ruby(probe);

    run.assert_passes();
    assert!(
        run.stdout.contains("ALL_OK"),
        "expected ALL_OK:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
