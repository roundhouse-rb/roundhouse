//! Wave 20b compiler & lowering parity regressions on CRuby (`--target ruby`).
//!
//! Covers:
//! 1. Receiverless `**options` keyword-splat forwarding in test classes
//!    (`forwarding::project_with_plans` + `kwsplat::rewrite_self_sends`).
//! 2. `f.select` with dynamic `include_blank:` expressions and dynamic
//!    `[label, value]` choice arrays (`form_builder` + `select_options_for`).
//! 3. `turbo_stream.update` with a non-record scalar ivar (no phantom partial).
//! 4. `link_to` / `button_to` URL lowering: non-route `reference_targets`
//!    String attribute, controller `helper_method` ending in `_path`, and
//!    dynamic-URL `button_to` with a block.
//! 5. `tag.public_send(name, **attrs)` lowered to `content_tag` rather than
//!    `<public-send>`.
//! 6. Partial `local_assigns[:x]` snapshotted when the partial also assigns
//!    local `x = ...`.
//! 7. Controller action with an early `return` ahead of an explicit `render`
//!    still invoking the default template render.
//! 8. Lexxy `allowed_tags` defaults and `Rails.application.config.to_prepare`
//!    lifting app-namespace boot hooks into `config/initializers.rb`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const WAVE20B_HELPER: &str = r##"module Wave20bHelper
  def self.svg_shape(name, attrs)
    tag.public_send(name, **attrs)
  end

  def dynamic_svg_icon
    tag.svg(viewBox: "0 0 24 24") do
      safe_join([[:circle, { cx: 12, cy: 12, r: 9 }]].map { |n, a| tag.public_send(n, **a) })
    end
  end

  def dynamic_options
    [["Default Choice", "default"], ["Custom Choice", "custom"]]
  end

  def dynamic_tag_box(label = nil, **attrs, &block)
    content_tag(:span, label, **attrs, &block)
  end
end
"##;

const WAVE20B_BOOT_HOOK: &str = r##"class Wave20bBootHook
  def self.events
    @events ||= []
  end

  def self.ran?
    @ran == true
  end

  def self.configure!(mode)
    events << "configure:#{mode}"
  end

  def self.mark_booted!
    @ran = true
    events << "to_prepare"
  end

  def self.install(_mode)
    events << "install"
  end
end
"##;

const WAVE20B_PRICE: &str = r##"class Wave20bPrice
  def source
    "https://pricing.example/source"
  end

  def source_label
    "Pricing Source"
  end
end
"##;

const WAVE20B_CONTROLLER: &str = r##"class Wave20bController < ApplicationController
  helper_method :back_path

  def show
    @article = Article.new(title: "custom")
    @blank_label = params[:default_blank] == "1" ? "Use org default" : "None"
    @price = Wave20bPrice.new
    @reset_url = "/wave20b/reset"
    @facts = OpenStruct.new(tone: "good", label: "PR OK")
    return load_page_state unless params[:frame] == "1"

    render plain: "frame-body"
  end

  def stream
    @active_count = 7
    respond_to do |format|
      format.turbo_stream
    end
  end

  private

  def back_path
    "/custom/back"
  end

  def load_page_state
    @loaded = true
  end
end
"##;

const WAVE20B_SHOW_VIEW: &str = r##"<%= form_with model: @article, url: "/wave20b" do |f| %>
  <%= f.select :title, dynamic_options, include_blank: @blank_label %>
<% end %>
<div class="links">
  <%= link_to @price.source_label, @price.source %>
  <%= link_to "Back", back_path %>
</div>
<div class="btn">
  <%= button_to @reset_url, method: :delete, class: "btn" do %><span>Reset</span><% end %>
</div>
<div class="icon"><%= dynamic_svg_icon %></div>
<div class="esc"><%= dynamic_tag_box("<script>alert(1)</script>", class: "lbl") %></div>
<div class="blk"><%= dynamic_tag_box(class: "lbl") do %><b>safe</b><% end %></div>
<div class="partial"><%= render "wave20b/fact_box", facts: @facts, show_auth: true %></div>
<div class="loaded"><%= @loaded ? "yes" : "no" %></div>
"##;

const WAVE20B_PARTIAL: &str = r##"<% if show_auth %>
  <% facts = { "action" => "deploy" } %>
  <span class="auth"><%= facts["action"] %></span>
<% end %>
<% if local_assigns[:facts]&.tone %>
  <span class="tone"><%= local_assigns[:facts].tone %>:<%= local_assigns[:facts].label %></span>
<% end %>
"##;

const WAVE20B_STREAM_VIEW: &str = r##"<%= turbo_stream.update "active_count", @active_count %>
"##;

const WAVE20B_TEST: &str = r##"require "test_helper"

class Wave20bControllerTest < ActionDispatch::IntegrationTest
  setup do
    @default_label = "fallback"
  end

  test "compiler parity wave 20b" do
    # 1. Receiverless **options forwarding into keyword helper with non-literal default
    assert_equal "fallback:custom", forward_call(value: "custom")
    assert_equal "override:custom", forward_call(label: "override", value: "custom")

    # 2. Full page render: early return implicit render, dynamic include_blank & select pairs,
    #    non-route string link_to, controller helper_method back_path, dynamic button_to block,
    #    tag.public_send, and local_assigns[:facts] surviving local reassignment.
    get "/wave20b?default_blank=1"
    assert_response :success
    body = response.body
    assert body.include?("<option value=\"\">Use org default</option>"), "dynamic include_blank missing: #{body}"
    assert body.include?("<option value=\"default\">Default Choice</option>"), "pair option missing: #{body}"
    assert body.include?("<option selected=\"selected\" value=\"custom\">Custom Choice</option>"), "selected pair missing: #{body}"
    assert body.include?("href=\"https://pricing.example/source\""), "non-route string link_to broken: #{body}"
    assert body.include?("href=\"/custom/back\""), "controller helper_method back_path broken: #{body}"
    assert body.include?("action=\"/wave20b/reset\""), "dynamic button_to block broken: #{body}"
    assert body.include?("<span>Reset</span>"), "button_to block body escaped or missing: #{body}"
    assert body.include?("<circle cx=\"12\" cy=\"12\" r=\"9\""), "tag.public_send broken: #{body}"
    assert !body.include?("public-send"), "tag.public_send emitted <public-send>: #{body}"
    assert body.include?("<span class=\"lbl\">&lt;script&gt;alert(1)&lt;/script&gt;</span>"), "nil-block content_tag did not escape content: #{body}"
    assert !body.include?("<script>alert(1)</script>"), "unescaped script leaked in nil-block content_tag: #{body}"
    assert body.include?("<span class=\"lbl\"><b>safe</b></span>"), "block content_tag dropped markup: #{body}"
    assert body.include?("<span class=\"auth\">deploy</span>"), "local facts assign broken: #{body}"
    assert body.include?("<span class=\"tone\">good:PR OK</span>"), "local_assigns[:facts] overwritten: #{body}"
    assert body.include?("<div class=\"loaded\">yes</div>"), "early return did not render default template: #{body}"

    # Frame path still takes explicit render
    get "/wave20b?frame=1"
    assert_response :success
    assert_equal "frame-body", response.body

    # 3. turbo_stream.update with non-record scalar ivar
    get "/wave20b/stream", headers: { "Accept" => "text/vnd.turbo-stream.html" }
    assert_response :success
    assert response.body.include?("<turbo-stream action=\"update\" target=\"active_count\"><template>7</template></turbo-stream>"), "turbo_stream scalar failed: #{response.body}"

    # 4. Rails.application.config.to_prepare ran AFTER top-level initializers
    #    and did not partially lift a block with local-variable dependencies.
    assert Wave20bBootHook.ran?, "to_prepare app hook did not run at boot"
    assert_equal ["configure:init", "to_prepare"], Wave20bBootHook.events
  end

  private

  def target_helper(value:, label: @default_label)
    "#{label}:#{value}"
  end

  def forward_call(**options)
    target_helper(**options)
  end
end
"##;

#[test]
fn cruby_wave20b_compiler_parity_end_to_end() {
    emit_and_run::real_blog()
        .write("app/helpers/wave20b_helper.rb", WAVE20B_HELPER)
        .write("app/models/wave20b_boot_hook.rb", WAVE20B_BOOT_HOOK)
        .write("app/models/wave20b_price.rb", WAVE20B_PRICE)
        .write(
            "config/initializers/wave20b_boot.rb",
            "Rails.application.config.to_prepare { Wave20bBootHook.mark_booted! }\nRails.application.config.to_prepare { Article.count }\nRails.application.config.to_prepare do\n  mode = ENV[\"WAVE20B_MODE\"]\n  Wave20bBootHook.install(mode)\nend\nWave20bBootHook.configure!(\"init\")\n",
        )
        .write("app/controllers/wave20b_controller.rb", WAVE20B_CONTROLLER)
        .write("app/views/wave20b/show.html.erb", WAVE20B_SHOW_VIEW)
        .write("app/views/wave20b/_fact_box.html.erb", WAVE20B_PARTIAL)
        .write("app/views/wave20b/stream.turbo_stream.erb", WAVE20B_STREAM_VIEW)
        .write("test/controllers/wave20b_controller_test.rb", WAVE20B_TEST)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave20b\", to: \"wave20b#show\"\n  get \"/wave20b/stream\", to: \"wave20b#stream\"\n",
        )
        .run_test("test/controllers/wave20b_controller_test.rb")
        .assert_passes();
}

#[test]
fn lexxy_gem_adds_default_allowed_tags() {
    let dir = std::env::temp_dir().join(format!(
        "roundhouse-wave20b-lexxy-tags-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app/models")).unwrap();
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(
        dir.join("config/routes.rb"),
        "Rails.application.routes.draw do\nend\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("Gemfile.lock"),
        "GEM\n  specs:\n    lexxy (0.9.31)\n",
    )
    .unwrap();
    let app = roundhouse::ingest::ingest_app(&dir).expect("ingest lexxy app");
    let _ = std::fs::remove_dir_all(&dir);
    for tag in ["video", "audio", "source", "embed", "table", "tbody", "tr", "th", "td"] {
        assert!(
            app.content_helper_allowed_tags.iter().any(|t| t == tag),
            "expected lexxy allowed_tags to contain {tag}, got {:?}",
            app.content_helper_allowed_tags
        );
    }
}
