//! Action View's text and media helpers called from an app helper: `truncate(text, length: 50)` in a helper module was
//! left a bare call that `check` passed and the page raised on. The expected page is Action View 8.1.4's own.

use super::emit_and_run;

const HELPERS: &str = r##"module ArticlesHelper
  def v_truncate(text) = truncate(text, length: 3)
  def v_truncate2(text) = truncate("some long text here", length: 9, separator: " ")
  def v_truncate_nested(text) = content_tag(:p, truncate("<b>bold text</b>", length: 12))
  def v_words(text) = word_wrap("aaa bbb ccc", line_width: 3)
  def v_j(text) = j("a'b")
  def v_js(text) = escape_javascript("a'b")
  def v_highlight(text) = highlight("a b c", "b")
  def v_excerpt(text) = excerpt("this is a long text", "is a", radius: 3)
  def v_excerpt_words(text) = excerpt("one two three four five", "three", separator: " ", radius: 1)
  def v_cycle_run(text) = (1..3).map { cycle("odd", "even", name: "rows") }.join(" ")
  def v_cycle_now(text) = current_cycle("rows")
  def v_simple(text) = simple_format("a\n\nb")
  def v_simple_opts(text) = simple_format("a\nb<script>x</script>", { class: "c" }, wrapper_tag: "div")
  def v_sentence(text) = to_sentence(["a", "b"])
  def v_sentence_three(text) = to_sentence([text, "b", tag.b("c")])
  def v_once(text) = escape_once("&lt;<b>")
  def v_cdata(text) = cdata_section("x")
  def v_unless(text) = link_to_unless(true, "x", "/")
  def v_unless_not(text) = link_to_unless(false, text, "/")
  def v_unless_block(text) = link_to_unless(true, "x", "/") { |name| "<#{name}>" }
  def v_truncate_more(text) = truncate("abcdef", length: 3) { "<b>" }
  def v_icon(text) = favicon_link_tag("/f.png", "rel" => "apple-touch-icon")
  def v_public(text) = audio_tag("a.mp3", skip_pipeline: true)
  def v_striplinks(text) = strip_links("<a href='/'>x</a>")
  def v_strip_text(text) = strip_links(text)
  def v_fav(text) = favicon_link_tag("/x.ico")
  def v_audio(text) = audio_tag("/x.mp3")
end
"##;

const VIEW: &str = r##"[truncate]<%= v_truncate(@article.title) %>
[truncate2]<%= v_truncate2(@article.title) %>
[truncate_nested]<%= v_truncate_nested(@article.title) %>
[words]<%= v_words(@article.title) %>
[j]<%= v_j(@article.title) %>
[js]<%= v_js(@article.title) %>
[highlight]<%= v_highlight(@article.title) %>
[excerpt]<%= v_excerpt(@article.title) %>
[excerpt_words]<%= v_excerpt_words(@article.title) %>
[cycle_run]<%= v_cycle_run(@article.title) %>
[cycle_now]<%= v_cycle_now(@article.title) %>
[simple]<%= v_simple(@article.title) %>
[simple_opts]<%= v_simple_opts(@article.title) %>
[sentence]<%= v_sentence(@article.title) %>
[sentence_three]<%= v_sentence_three(@article.title) %>
[once]<%= v_once(@article.title) %>
[cdata]<%= v_cdata(@article.title) %>
[unless]<%= v_unless(@article.title) %>
[unless_not]<%= v_unless_not(@article.title) %>
[unless_block]<%= v_unless_block(@article.title) %>
[truncate_more]<%= v_truncate_more(@article.title) %>
[icon]<%= v_icon(@article.title) %>
[public]<%= v_public(@article.title) %>
[striplinks]<%= v_striplinks(@article.title) %>
[strip_text]<%= v_strip_text(@article.title) %>
[fav]<%= v_fav(@article.title) %>
[audio]<%= v_audio(@article.title) %>
"##;

const WANT: &str = r##"[truncate]...
[truncate2]some...
[truncate_nested]<p>&lt;b&gt;bold t...</p>
[words]aaa
bbb
ccc
[j]a\&#39;b
[js]a\&#39;b
[highlight]a <mark>b</mark> c
[excerpt]...is is a lo...
[excerpt_words]...two three four...
[cycle_run]odd even odd
[cycle_now]odd
[simple]<p>a</p>

<p>b</p>
[simple_opts]<div class="c">a
<br />bx</div>
[sentence]a and b
[sentence_three]&lt;i&gt;abc, b, and <b>c</b>
[once]&lt;&lt;b&gt;
[cdata]<![CDATA[x]]>
[unless]x
[unless_not]<a href="/">&lt;i&gt;abc</a>
[unless_block]&lt;x&gt;
[truncate_more]...&lt;b&gt;
[icon]<link rel="apple-touch-icon" type="image/x-icon" href="/f.png" />
[public]<audio src="/audios/a.mp3"></audio>
[striplinks]x
[strip_text]&lt;i&gt;abc&lt;/i&gt;
[fav]<link rel="icon" type="image/x-icon" href="/x.ico" />
[audio]<audio src="/x.mp3"></audio>
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/helpers/articles_helper.rb", HELPERS).write("app/views/articles/show.html.erb", VIEW)
}

#[test]
fn an_app_helper_calls_the_text_helpers() {
    let script = format!(
        "page = Views::Articles.show(Article.new(title: \"<i>abc\", body: \"A body long enough.\"))\nwant = {WANT:?}\n\
         page.lines.zip(want.lines).each {{ |got, line| raise \"want #{{line}}got  #{{got}}\" unless got == line }}\n\
         raise \"size\" unless page.lines.size == want.lines.size\nputs \"text helpers passed\"\n"
    );
    let run = app().run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("text helpers passed"), "{}", run.stdout);
}

const TEMPLATE: &str = r##"[feed]<%= auto_discovery_link_tag :atom, "/f?a&b", title: "T" %>
[css]<%= stylesheet_path "/a.css" %>
[fields]<%= field_set_tag "a<b>", class: "c" do %><p><%= @article.title %></p><% end %>
[fields_text]<%= field_set_tag("a") { "<b>" } %>
[cycle]<%= cycle "a", "b" %><%= cycle "a", "b" %>
[icon]<%= favicon_link_tag "/f.ico" %>
[video]<%= video_tag "/a.mp4", size: "1x2" %>
[once]<%= escape_once("&lt;<" + @article.title) %><%= ERB::Util.html_escape_once("&amp;&") %>
[json]<%= raw json_escape(["</script>&"].to_json) %><%= json_escape("<") %>
[cdata]<%= cdata_section("a]]>b") %>
[anchor]<%= article_path(1, anchor: "a b/c?d") %>
"##;

const TEMPLATE_WANT: &str = r##"[feed]<link rel="alternate" type="application/atom+xml" title="T" href="/f?a&amp;b" />
[css]/a.css
[fields]<fieldset class="c"><legend>a&lt;b&gt;</legend><p>&lt;i&gt;abc</p></fieldset>
[fields_text]<fieldset><legend>a</legend>&lt;b&gt;</fieldset>
[cycle]ab
[icon]<link rel="icon" type="image/x-icon" href="/f.ico" />
[video]<video width="1" height="2" src="/a.mp4"></video>
[once]&lt;&lt;&lt;i&gt;abc&amp;&amp;
[json]["\u003c/script\u003e\u0026"]\u003c
[cdata]<![CDATA[a]]]]><![CDATA[>b]]>
[anchor]/articles/1#a%20b/c?d
"##;

#[test]
fn a_template_calls_them_too() {
    let run = emit_and_run::real_blog().write("app/views/articles/show.html.erb", TEMPLATE).run_ruby(&format!(
        "page = Views::Articles.show(Article.new(title: \"<i>abc\", body: \"A body long enough.\"))\nwant = {TEMPLATE_WANT:?}\n\
         raise page unless page == want\nputs \"template helpers passed\"\n"
    ));
    run.assert_passes();
    assert!(run.stdout.contains("template helpers passed"), "{}", run.stdout);
}

/// A name the analyzer types and nothing answers was silent on every target, and the page raised.
#[test]
fn a_helper_without_a_runtime_is_reported() {
    let page = "<%= sanitize_css \"color: red\" %><%= auto_discovery_link_tag :rss, { action: \"feed\" } %><%= time_zone_options_for_select %>\n";
    let app = emit_and_run::real_blog().write("app/views/articles/show.html.erb", page);
    let (_, errors) = app.emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("not `url_for` options")), "{errors:#?}");
    for name in ["sanitize_css", "time_zone_options_for_select"] {
        assert!(errors.iter().any(|e| e.contains(&format!("`{name}` has no runtime"))), "{name}: {errors:#?}");
    }
}

/// Spinel has the shared ones; the rest are reported there, not left for the page to raise on.
#[test]
fn spinel_reports_the_ones_it_has_no_runtime_for() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    for name in ["cycle", "excerpt", "highlight", "to_sentence", "audio_tag"] {
        assert!(errors.iter().any(|e| e.contains(&format!("`{name}` has "))), "{name}: {errors:#?}");
    }
    for name in ["truncate", "word_wrap", "escape_javascript", "escape_once", "cdata_section"] {
        assert!(!errors.iter().any(|e| e.contains(&format!("`{name}` has "))), "{name}: {errors:#?}");
    }
}

/// `break` answers the block's own String, which carries no mark.
#[test]
fn a_break_from_a_highlight_block_is_escaped() {
    let page = "<% content_for(:slot) { highlight(@article.title, \"abc\") { break @article.title } } %><%= content_for(:slot) %>\n";
    let run = emit_and_run::real_blog().write("app/views/articles/show.html.erb", page).run_ruby(
        "page = Views::Articles.show(Article.new(title: \"<i>abc\", body: \"A body long enough.\"))\n\
         raise page unless page.strip == \"&lt;i&gt;abc\"\nputs \"break passed\"\n",
    );
    run.assert_passes();
    assert!(run.stdout.contains("break passed"), "{}", run.stdout);
}

/// Spinel has no mark to read at run time: `sanitize`'s answer was escaped again there (`&` as `&amp;amp;`).
#[test]
fn spinel_writes_a_helpers_markup_once() {
    let page = "<%= sanitize(@article.title) %><%= strip_tags(@article.title) %><%= escape_once(@article.title) %><%= cdata_section(@article.title) %>\
                <%= html_escape_once(@article.title) %><%= ERB::Util.html_escape_once(@article.title) %><%= truncate(@article.title) %>\n";
    let (emitted, errors) = emit_and_run::real_blog().write("app/views/articles/show.html.erb", page).emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let view = std::fs::read_to_string(emitted.join("app/views/articles/show.rb")).unwrap();
    for name in ["sanitize", "strip_tags", "escape_once", "cdata_section"] {
        assert!(view.contains(&format!("io << ActionView::ViewHelpers.{name}(")), "{name}: {view}");
    }
    assert_eq!(view.matches("io << ActionView::ViewHelpers.escape_once(").count(), 2, "{view}");
    assert!(view.contains("io << ERB::Util.html_escape_once("), "{view}");
    assert!(view.contains("html_escape(ActionView::ViewHelpers.truncate("), "{view}");
}

/// `check` refused this one where the helper itself was let through, though the emit runs both.
#[test]
fn a_module_a_helper_includes_calls_simple_format() {
    let app = || {
        emit_and_run::real_blog()
            .write("lib/formatting.rb", "module Formatting\n  def paragraph(text) = simple_format(text)\nend\n")
            .write("app/helpers/application_helper.rb", "module ApplicationHelper\n  include Formatting\nend\n")
            .write("app/views/articles/show.html.erb", "<%= paragraph(@article.title) %>\n")
    };
    let run = app().run_ruby(
        "page = Views::Articles.show(Article.new(title: \"a\\n\\n<b>b</b><script>x</script>\", body: \"A body long enough.\"))\n\
         raise page unless page == \"<p>a</p>\\n\\n<p><b>b</b>x</p>\\n\"\nputs \"included passed\"\n",
    );
    run.assert_passes();
    assert!(run.stdout.contains("included passed"), "{}", run.stdout);
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.iter().any(|e| e.contains("simple_format")), "{errors:#?}");
}
