//! Emitted view `.rb` files (HTML ERB and jbuilder) carry
//! `# frozen_string_literal: true` so CRuby does not allocate fresh mutable
//! Strings for every static HTML/JSON chunk and proven read-only helper
//! literal on each request, matching Rails' Erubi freezing of template text.
//! String literals in non-frozen templates that can escape through variables,
//! containers, or arbitrary calls stay mutable via
//! `IrHint::MutableStringLiteral` (`+"…"`).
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
            "  root \"articles#index\"\n  get \"/frozen-probe\", to: \"frozen_probes#show\"\n  get \"/frozen-probe/clean\", to: \"frozen_probes#clean\"\n  get \"/frozen-probe/erb-header\", to: \"frozen_probes#erb_header\"\n  get \"/frozen-probe/mutable-json\", to: \"frozen_probes#mutable_json\"\n  get \"/frozen-probe/assoc-chain\", to: \"frozen_probes#assoc_chain\"\n  get \"/frozen-probe/seg/:name\", to: \"frozen_probes#seg\", as: :frozen_seg\n  direct(:frozen_mut) { |s| s << \"!\"; \"/m/#{s}\" }\n",
        )
        .write(
            "app/helpers/frozen_probes_helper.rb",
            r#"module FrozenProbesHelper
  def mutate_arg(s)
    s << "!"
  end
end
"#,
        )
        .write(
            "app/controllers/frozen_probes_controller.rb",
            r#"class FrozenProbesController < ApplicationController
  def show
    @names = [ "doc-01.html", "a b/ü&~x", "josé" ]
    @suffix = "b"
    @flag = true
  end

  def clean
    @names = [ "doc-01.html", "a b/ü&~x", "josé" ]
  end

  def erb_header
  end

  def mutable_json
  end

  def assoc_chain
    @article = Article.first
  end

  def seg
    render plain: params[:name]
  end
end
"#,
        )
        .write(
            "app/views/frozen_probes/clean.html.erb",
            r#"<p id="clean-static">hello clean</p>
<p id="clean-count"><%= pluralize(@names.size, "page") %></p>
<ul id="clean-list"><% @names.each do |name| %><li><a href="<%= ERB::Util.url_encode(name) %>"><%= File.basename(name, ".*") %></a></li><% end %></ul>
"#,
        )
        .write(
            "app/views/frozen_probes/assoc_chain.html.erb",
            r#"<p id="assoc-static">hello chain</p>
<p id="assoc-ids"><%= @article.comments.order(:id).map(&:id).sum %></p>
"#,
        )
        .write(
            "app/views/frozen_probes/show.html.erb",
            r#"<p id="static-chunk">hello static</p>
<p id="non-frozen-probe"><%= "user-probe".frozen? %></p>
<% buf = "" ; buf << "mutated-local" %><p id="local"><%= buf %></p>
<p id="direct-concat"><%= "".concat("direct-concat") %></p>
<p id="direct-shovel"><%= "a" << @suffix %></p>
<p id="direct-setbyte"><%= "a".setbyte(0, 98) %></p>
<p id="array-escape"><%= ["a"].first << "b" %></p>
<p id="percent-w-escape"><%= %w[a b].first << "c" %></p>
<p id="hash-escape"><%= { k: "a" }[:k] << "b" %></p>
<% branched = @flag ? "a" : "b" ; branched << "c" %><p id="branch-escape"><%= branched %></p>
<p id="helper-escape"><%= mutate_arg("a") %></p>
<p id="file-basename"><%= File.basename("doc-01.html", ".*") %></p>
<p id="encoded"><% @names.each do |n| %><%= url_encode(n) %>|<% end %></p>
<p id="short-u"><%= u("a b/ü&~x") %></p>
<p id="seg"><%= frozen_seg_path("a/b?c#d josé") %></p>
<p id="direct-mut"><%= frozen_mut_path("a") %></p>
"#,
        )
        .write(
            "app/views/frozen_probes/erb_header.html.erb",
            "# frozen_string_literal: true\n<p id=\"erb-header-escape\"><%= [\"a\"].first << \"b\" %></p>\n",
        )
        .write(
            "app/views/frozen_probes/show.json.jbuilder",
            "# frozen_string_literal: true\njson.frozen \"jbuilder-probe\".frozen?\njson.unfrozen((+\"a\") << \"b\")\n",
        )
        .write(
            "app/views/frozen_probes/mutable_json.json.jbuilder",
            "# prose frozen_string_literal: true\njson.first 1\n# frozen_string_literal: true\njson.escaped([\"a\"].first << \"b\")\n",
        )
        .write(
            "test/controllers/frozen_probes_controller_test.rb",
            r##"require "test_helper"

class FrozenProbesControllerTest < ActionDispatch::IntegrationTest
  test "emitted view static chunks are frozen while non-frozen ERB literals stay mutable and URL escaping returns UTF-8" do
    get "/frozen-probe/clean"
    assert_response :success
    assert_includes response.body, "<p id=\"clean-static\">hello clean</p>"
    assert_includes response.body, "<p id=\"clean-count\">3 pages</p>"
    assert_includes response.body, "<li><a href=\"doc-01.html\">doc-01</a></li>"
    assert_includes response.body, "<li><a href=\"jos%C3%A9\">josé</a></li>"

    get "/frozen-probe"
    assert_response :success
    assert_includes response.body, "<p id=\"static-chunk\">hello static</p>"
    assert_includes response.body, "<p id=\"non-frozen-probe\">false</p>"
    assert_includes response.body, "<p id=\"local\">mutated-local</p>"
    assert_includes response.body, "<p id=\"direct-concat\">direct-concat</p>"
    assert_includes response.body, "<p id=\"direct-shovel\">ab</p>"
    assert_includes response.body, "<p id=\"direct-setbyte\">98</p>"
    assert_includes response.body, "<p id=\"array-escape\">ab</p>"
    assert_includes response.body, "<p id=\"percent-w-escape\">ac</p>"
    assert_includes response.body, "<p id=\"hash-escape\">ab</p>"
    assert_includes response.body, "<p id=\"branch-escape\">ac</p>"
    assert_includes response.body, "<p id=\"helper-escape\">a!</p>"
    assert_includes response.body, "<p id=\"file-basename\">doc-01</p>"
    assert_includes response.body, "<p id=\"encoded\">doc-01.html|a%20b%2F%C3%BC%26~x|jos%C3%A9|</p>"
    assert_includes response.body, "<p id=\"short-u\">a%20b%2F%C3%BC%26~x</p>"
    assert_includes response.body, "<p id=\"seg\">/frozen-probe/seg/a%2Fb%3Fc%23d%20jos%C3%A9</p>"
    assert_includes response.body, "<p id=\"direct-mut\">/m/a!</p>"

    get "/frozen-probe/assoc-chain"
    assert_response :success
    assert_includes response.body, "<p id=\"assoc-static\">hello chain</p>"
    assert_match(/<p id="assoc-ids">\d+<\/p>/, response.body)

    get "/frozen-probe/erb-header"
    assert_response :success
    assert_includes response.body, "# frozen_string_literal: true"
    assert_includes response.body, "<p id=\"erb-header-escape\">ab</p>"

    get "/frozen-probe.json"
    assert_response :success
    assert_includes response.body, "\"frozen\":true"
    assert_includes response.body, "\"unfrozen\":\"ab\""

    get "/frozen-probe/mutable-json.json"
    assert_response :success
    assert_includes response.body, "\"first\":1"
    assert_includes response.body, "\"escaped\":\"ab\""

    assert_equal Encoding::UTF_8, ActionView::ViewHelpers.erb_url_encode("josé").encoding
    assert_equal Encoding::UTF_8, ActionView::ViewHelpers.erb_url_encode("café".encode("ISO-8859-1")).encoding
    assert_equal "caf%E9", ActionView::ViewHelpers.erb_url_encode("café".encode("ISO-8859-1"))
    utf16 = ActionView::ViewHelpers.erb_url_encode("café".encode("UTF-16LE"))
    assert_equal Encoding::UTF_8, utf16.encoding
    assert_equal "c%00a%00f%00%E9%00", utf16
    assert_equal "<a>c%00a%00f%00%E9%00</a>", ("<a>".dup << utf16 << "</a>")
    bin = ActionView::ViewHelpers.erb_url_encode("\x80\xFF".b)
    assert_equal Encoding::UTF_8, bin.encoding
    assert_equal "%80%FF", bin
    assert_equal Encoding::UTF_8, ActionView::ViewHelpers.escape_segment("josé").encoding
    assert_equal Encoding::UTF_8, ActionView::ViewHelpers.escape_segment("plain".b.freeze).encoding
    assert_equal "%80%FF", ActionView::ViewHelpers.escape_segment("\x80\xFF".b)
  end
end
"##,
        )
}

#[test]
fn emitted_views_carry_frozen_string_literal_pragma() {
    let (ruby_out, ruby_errors) = app().emit(BuildTarget::Ruby);
    assert!(ruby_errors.is_empty(), "{}", ruby_errors.join("\n"));

    // Clean HTML template (no escaping user literals): file-wide pragma + bare chunks.
    let clean_rb = std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/clean.rb"))
        .expect("app/views/frozen_probes/clean.rb");
    assert!(
        clean_rb.starts_with("# frozen_string_literal: true\n"),
        "expected frozen_string_literal pragma on clean HTML view:\n{clean_rb}"
    );
    assert!(
        clean_rb.contains(r#"io << "<p id=\"clean-static\">hello clean</p>"#),
        "expected bare static HTML chunk under pragma:\n{clean_rb}"
    );

    // Mixed non-frozen HTML template (contains escaping user literals): no file-wide
    // pragma, but static HTML chunks and proven read-only stdlib literals use `.freeze`.
    let html_rb = std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/show.rb"))
        .expect("app/views/frozen_probes/show.rb");
    assert!(
        !html_rb.starts_with("# frozen_string_literal: true\n"),
        "expected non-frozen HTML view with escaping literals to omit pragma:\n{html_rb}"
    );
    assert!(
        html_rb.lines().any(|line| {
            line.contains(r#"<p id=\"static-chunk\">hello static</p>"#)
                && line.trim_end().ends_with(".freeze")
        }),
        "expected frozen static-chunk literal in mixed view:\n{html_rb}"
    );
    assert!(
        html_rb.contains(r#"File.basename("doc-01.html".freeze, ".*".freeze)"#),
        "expected frozen File.basename literals:\n{html_rb}"
    );
    assert!(html_rb.contains("erb_url_encode("), "{html_rb}");

    // A clean view whose association chain the relation pass rewrites keeps the pragma: its rebuilt
    // `io << chunk` appends stay proven appends.
    let chain_rb = std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/assoc_chain.rb"))
        .expect("app/views/frozen_probes/assoc_chain.rb");
    assert!(
        chain_rb.contains("ActiveRecord::Relation.new(Comment)"),
        "expected the view's association chain rewritten onto a relation:\n{chain_rb}"
    );
    assert!(
        chain_rb.starts_with("# frozen_string_literal: true\n"),
        "expected frozen_string_literal pragma on a clean view the relation pass rewrote:\n{chain_rb}"
    );

    // ERB template starting with `# frozen_string_literal: true` text must NOT be treated as a Ruby pragma.
    let erb_header_rb = std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/erb_header.rb"))
        .expect("app/views/frozen_probes/erb_header.rb");
    assert!(
        !erb_header_rb.starts_with("# frozen_string_literal: true\n"),
        "expected ERB template starting with pragma text to omit pragma:\n{erb_header_rb}"
    );

    // Jbuilder with `# frozen_string_literal: true`: file-wide pragma.
    let json_rb = std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/show_json.rb"))
        .expect("app/views/frozen_probes/show_json.rb");
    assert!(
        json_rb.starts_with("# frozen_string_literal: true\n"),
        "expected frozen_string_literal pragma on frozen jbuilder view:\n{json_rb}"
    );

    // Non-frozen jbuilder with container escape: no file-wide pragma, frozen JSON chunks.
    let mutable_json_rb =
        std::fs::read_to_string(ruby_out.join("app/views/frozen_probes/mutable_json_json.rb"))
            .expect("app/views/frozen_probes/mutable_json_json.rb");
    assert!(
        !mutable_json_rb.starts_with("# frozen_string_literal: true\n"),
        "expected mutable jbuilder view to omit pragma:\n{mutable_json_rb}"
    );
    assert!(
        mutable_json_rb.contains(".freeze"),
        "expected static JSON chunks frozen in mutable jbuilder view:\n{mutable_json_rb}"
    );

    let (spinel_out, spinel_errors) = app().emit(BuildTarget::Spinel);
    assert!(spinel_errors.is_empty(), "{}", spinel_errors.join("\n"));
    let clean_rbs = std::fs::read_to_string(spinel_out.join("app/views/frozen_probes/clean.rbs"))
        .expect("app/views/frozen_probes/clean.rbs");
    assert!(
        !clean_rbs.starts_with("# frozen_string_literal"),
        "RBS sidecar should not carry Ruby magic comment:\n{clean_rbs}"
    );
}

#[test]
fn frozen_view_literals_and_cruby_url_encode_run_cleanly() {
    app().run_test("test/controllers/frozen_probes_controller_test.rb").assert_passes();
}
