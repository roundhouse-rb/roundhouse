//! Emitted view `.rb` files (HTML ERB and jbuilder) carry
//! `# frozen_string_literal: true` so CRuby does not allocate fresh mutable
//! Strings for every static HTML chunk and helper literal on each request,
//! matching Rails' Erubi freezing of template text. Mutable string literals
//! inside non-frozen ERB snippets (`buf = ""; buf << "a"`, `"".concat("b")`)
//! stay mutable via `IrHint::MutableStringLiteral` (`+"…"`).
//!
//! On the CRuby overlay, `ActionView::ViewHelpers.erb_url_encode` and
//! `escape_segment` also ride C-accelerated paths (`CGI.escapeURIComponent`
//! and a single-pass byte regexp table) instead of byte-by-byte O(N^2) loops.

use roundhouse::project::BuildTarget;

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/frozen-probe\", to: \"frozen_probes#show\"\n  get \"/frozen-probe/seg/:name\", to: \"frozen_probes#seg\", as: :frozen_seg\n",
        )
        .write(
            "app/controllers/frozen_probes_controller.rb",
            r#"class FrozenProbesController < ApplicationController
  def show
    @names = [ "doc-01.html", "a b/ü&~x", "josé" ]
    @suffix = "b"
  end

  def seg
    render plain: params[:name]
  end
end
"#,
        )
        .write(
            "app/views/frozen_probes/show.html.erb",
            r#"<p id="frozen"><%= "static-probe".frozen? %></p>
<% buf = "" ; buf << "mutated-local" %><p id="local"><%= buf %></p>
<p id="direct-concat"><%= "".concat("direct-concat") %></p>
<p id="direct-shovel"><%= "a" << @suffix %></p>
<p id="encoded"><% @names.each do |n| %><%= url_encode(n) %>|<% end %></p>
<p id="short-u"><%= u("a b/ü&~x") %></p>
<p id="seg"><%= frozen_seg_path("a/b?c#d josé") %></p>
"#,
        )
        .write(
            "app/views/frozen_probes/show.json.jbuilder",
            "json.frozen \"jbuilder-probe\".frozen?\n",
        )
        .write(
            "test/controllers/frozen_probes_controller_test.rb",
            r#"require "test_helper"

class FrozenProbesControllerTest < ActionDispatch::IntegrationTest
  test "emitted view literals are frozen while mutable ERB snippets and URL escaping work" do
    get "/frozen-probe"
    assert_response :success
    assert_includes response.body, "<p id=\"frozen\">true</p>"
    assert_includes response.body, "<p id=\"local\">mutated-local</p>"
    assert_includes response.body, "<p id=\"direct-concat\">direct-concat</p>"
    assert_includes response.body, "<p id=\"direct-shovel\">ab</p>"
    assert_includes response.body, "<p id=\"encoded\">doc-01.html|a%20b%2F%C3%BC%26~x|jos%C3%A9|</p>"
    assert_includes response.body, "<p id=\"short-u\">a%20b%2F%C3%BC%26~x</p>"
    assert_includes response.body, "<p id=\"seg\">/frozen-probe/seg/a%2Fb%3Fc%23d%20jos%C3%A9</p>"
    assert_equal Encoding::UTF_8, ActionView::ViewHelpers.erb_url_encode("josé").encoding
    assert_equal Encoding::UTF_8, ActionView::ViewHelpers.escape_segment("josé").encoding
    assert_equal Encoding::UTF_8, ActionView::ViewHelpers.escape_segment("plain".b.freeze).encoding
    assert_equal "%80%FF", ActionView::ViewHelpers.erb_url_encode("\x80\xFF".b)
    assert_equal "%80%FF", ActionView::ViewHelpers.escape_segment("\x80\xFF".b)
  end
end
"#,
        )
}

#[test]
fn emitted_views_carry_frozen_string_literal_pragma() {
    let (ruby_out, ruby_errors) = app().emit(BuildTarget::Ruby);
    assert!(ruby_errors.is_empty(), "{}", ruby_errors.join("\n"));

    let html_rb = std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/show.rb"))
        .expect("app/views/frozen_probes/show.rb");
    assert!(
        html_rb.starts_with("# frozen_string_literal: true\n"),
        "expected frozen_string_literal pragma on HTML view:\n{html_rb}"
    );
    assert!(html_rb.contains("erb_url_encode("), "{html_rb}");

    let json_rb = std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/show_json.rb"))
        .expect("app/views/frozen_probes/show_json.rb");
    assert!(
        json_rb.starts_with("# frozen_string_literal: true\n"),
        "expected frozen_string_literal pragma on jbuilder view:\n{json_rb}"
    );

    let (spinel_out, spinel_errors) = app().emit(BuildTarget::Spinel);
    assert!(spinel_errors.is_empty(), "{}", spinel_errors.join("\n"));
    let html_rbs = std::fs::read_to_string(spinel_out.join("app/views/frozen_probes/show.rbs"))
        .expect("app/views/frozen_probes/show.rbs");
    assert!(
        !html_rbs.starts_with("# frozen_string_literal"),
        "RBS sidecar should not carry Ruby magic comment:\n{html_rbs}"
    );
}

#[test]
fn frozen_view_literals_and_cruby_url_encode_run_cleanly() {
    app().run_test("test/controllers/frozen_probes_controller_test.rb").assert_passes();
}
