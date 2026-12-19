//! End-to-end tests for:
//! - strict locals empty-hash default (`data: {}, aria: {}`)
//! - 1-arg `local_assigns.fetch(:place)`
//! - `<% frame = capture do %>...<% end %>` with ERB markup & turbo_frame_tag inside
//! - route helper `**hash` splat preserved across `rewrite_predicates` (`<% src = foo_path(**opts) %>`)
//! - `ActiveSupport::TimeZone#today`, `#yesterday`, `#tomorrow`
//! - helper-module ivar memoization writes routed to `ActionController::Current.controller`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn strict_hash_default_capture_route_splat_timezone_today_and_helper_ivar_memo_run_on_ruby() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"widgets\" => \"widgets#index\", as: :widgets\n",
        )
        .write(
            "app/controllers/widgets_controller.rb",
            r#"class WidgetsController < ApplicationController
  def index
    @return_to = params[:return_to]
  end
end
"#,
        )
        .write(
            "app/helpers/widgets_helper.rb",
            r##"module WidgetsHelper
  def widget_zone_dates
    z = ActiveSupport::TimeZone["UTC"]
    [z.today.is_a?(Date), z.yesterday == z.today - 1, z.tomorrow == z.today + 1].join(",")
  end

  def memoized_banner
    return @memoized_banner if defined?(@memoized_banner)

    @memoized_banner = "banner:#{params[:tag] || "default"}"
  end

  def bump_count
    @count = 1
    @count += 1
    @count &&= @count * 10
    @first, @second = "x", "y"
    counted
  end

  def counted
    "#{@count}:#{@first}#{@second}"
  end

  def pair_joined
    (@first, @second = "p", "q").join("+") + "/#{@first}"
  end

  def masgn_named
    @masgn
    (@masgn, @other = 1, 2).join("+")
  end
end
"##,
        )
        .write(
            "app/views/widgets/_panel.html.erb",
            r##"<%# locals: (id:, title:, data: {}, aria: {}) -%>
<%= tag.aside id: id, aria: { labelledby: "#{id}_t", **aria }, data: { kind: "panel", **data } do %>
  <h2 id="<%= id %>_t"><%= title %></h2>
  <%= yield %>
<% end %>
"##,
        )
        .write(
            "app/views/widgets/_place_badge.html.erb",
            r#"<span data-place="<%= local_assigns.fetch(:place) %>">ok</span>"#,
        )
        .write(
            "app/views/widgets/_captured_box.html.erb",
            r#"<%# locals: (return_to: nil) -%>
<% src = widgets_path(**{ return_to: return_to }.compact) %>
<% frame = capture do %>
  <%= turbo_frame_tag "box_frame", src: src, loading: :lazy do %>
    <p>Loading…</p>
  <% end %>
<% end %>
<div class="captured"><%= frame %></div>
"#,
        )
        .write(
            "app/views/widgets/index.html.erb",
            r#"<%= render layout: "widgets/panel", locals: { id: "p1", title: "Hello" } do %>
  <%= render "widgets/place_badge", place: "sidebar" %>
  <%= render "widgets/captured_box", return_to: @return_to %>
  <p class="dates"><%= widget_zone_dates %></p>
  <p class="memo"><%= memoized_banner %>|<%= memoized_banner %></p>
  <p class="bump"><%= bump_count %></p>
  <p class="pair"><%= pair_joined %></p>
  <p class="masgn"><%= masgn_named %></p>
<% end %>
"#,
        )
        .run_ruby(
            r#"
require "stringio"
require "./main"
def req(path, qs = "")
  out = StringIO.new
  Main.run({
    "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => qs,
    "SERVER_NAME" => "localhost", "SERVER_PORT" => "3000", "HTTP_HOST" => "localhost:3000"
  }, StringIO.new, out)
  out.string.split("\r\n\r\n", 2)[1]
end

body1 = req("/widgets", "return_to=%2Finbox&tag=first")
raise "missing panel attrs:\n#{body1}" unless body1.include?('data-kind="panel"') && body1.include?('aria-labelledby="p1_t"')
raise "missing place badge:\n#{body1}" unless body1.include?('data-place="sidebar"')
raise "missing captured turbo-frame (must be unescaped!):\n#{body1}" unless body1.include?('<turbo-frame') && body1.include?('src="/widgets?return_to=%2Finbox"') && !body1.include?('&lt;turbo-frame')
raise "bad zone dates:\n#{body1}" unless body1.include?('<p class="dates">true,true,true</p>')
raise "bad memoized_banner #1:\n#{body1}" unless body1.include?('<p class="memo">banner:first|banner:first</p>')
raise "compound helper ivar writes:\n#{body1}" unless body1.include?('<p class="bump">20:xy</p>')
raise "multiple assignment value:\n#{body1}" unless body1.include?('<p class="pair">p+q/p</p>')
raise "an @masgn target:\n#{body1}" unless body1.include?('<p class="masgn">1+2</p>')

# Second request MUST get fresh per-request memoization, not stale "first"
body2 = req("/widgets", "tag=second")
raise "missing empty-splat src:\n#{body2}" unless body2.include?('src="/widgets"')
raise "stale memoized_banner #2:\n#{body2}" unless body2.include?('<p class="memo">banner:second|banner:second</p>')

puts "ALL_PR13_OK"
"#,
        );

    assert!(
        run.stdout.contains("ALL_PR13_OK"),
        "expected ALL_PR13_OK, got:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
}
