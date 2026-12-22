//! End-to-end tests for:
//! - helper delegation of `controller_path`, `controller_name`, `action_name`
//! - `local_assigns.fetch(:k, default)`, `local_assigns.fetch(:k) { default }`, `local_assigns.key?(:k)`
//! - `@tag` ivar not shadowing `tag.<elem>` TagBuilder in views
//! - non-ERB value blocks in `<% content_for(:title) { "Title" } %>` and `<% content_for(:head) { tag.meta(...) } %>`
//! - `default_render` in controllers (directly and via private helper)

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn helper_context_local_assigns_tag_shadow_content_for_value_and_default_render_run_on_ruby() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"showcase\" => \"showcases#index\"\n  get \"showcase/:id\" => \"showcases#show\"\n",
        )
        .write(
            "app/helpers/nav_context_helper.rb",
            r##"module NavContextHelper
  def nav_summary
    "#{controller_path}##{action_name}(#{controller_name})"
  end
end
"##,
        )
        .write(
            "app/controllers/showcases_controller.rb",
            r##"class ShowcasesController < ApplicationController
  def index
    @tag = nil
    @label = "hello"
    render_with_timing
  end

  def show
    @tag = "ruby"
    @label = "detail"
    default_render
  end

  private

  def render_with_timing
    response.set_header("X-Timed", "yes")
    default_render
  end
end
"##,
        )
        .write(
            "app/views/showcases/_badge.html.erb",
            r##"<% enabled = local_assigns.fetch(:enabled, true) %>
<% fallback = local_assigns.fetch(:fallback) { "computed" } %>
<% has_flag = local_assigns.key?(:flag) %>
<span data-enabled="<%= enabled %>" data-fallback="<%= fallback %>" data-has-flag="<%= has_flag %>"><%= label %></span>"##,
        )
        .write(
            "app/views/showcases/index.html.erb",
            r##"<% content_for(:title) { "Showcase Title" } %>
<% content_for(:head) { tag.meta(name: "view-transition", content: "same-origin") } %>
<%= tag.section class: "box" do %>
  nav=<%= nav_summary %>|tag=<%= @tag || "none" %>
  <%= render "showcases/badge", label: @label, enabled: false %>
  <%= render "showcases/badge", label: "b2", flag: true %>
<% end %>
"##,
        )
        .write(
            "app/views/showcases/show.html.erb",
            r##"<%= tag.div class: "detail" do %>nav=<%= nav_summary %>|tag=<%= @tag %>|label=<%= @label %><% end %>"##,
        )
        .edit(
            "app/views/layouts/application.html.erb",
            "</head>",
            "<title><%= content_for(:title) %></title><%= content_for(:head) %></head>",
        )
        .run_ruby(
            r##"
req = ->(path) {
  out = StringIO.new
  Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "HTTP_ACCEPT" => "text/html" }, StringIO.new(""), out)
  out.string
}

idx = req.call("/showcase")
raise "idx:\n#{idx}" unless idx.start_with?("Status: 200") &&
  idx.include?("X-Timed: yes") &&
  idx.include?("<title>Showcase Title</title>") &&
  idx.include?('<meta name="view-transition" content="same-origin">') &&
  idx.include?('<section class="box">') &&
  idx.include?("nav=showcases#index(showcases)|tag=none") &&
  idx.include?('data-enabled="false" data-fallback="computed" data-has-flag="false">hello</span>') &&
  idx.include?('data-enabled="true" data-fallback="computed" data-has-flag="true">b2</span>')

shw = req.call("/showcase/42")
raise "shw:\n#{shw}" unless shw.start_with?("Status: 200") &&
  shw.include?('<div class="detail">nav=showcases#show(showcases)|tag=ruby|label=detail</div>')

puts "all PR10 checks passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("all PR10 checks passed"), "{}", run.stdout);
}
