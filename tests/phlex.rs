//! Phlex components (`ingest::phlex`): rewritten at ingest into appends
//! to an output buffer, and the gem never compiled from its source. The
//! expected HTML is what Phlex 2.4.1 and 3.0.0.beta2 themselves render
//! for the same components and calls.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::gems::{fate_of, GemFate};
use roundhouse::ingest::{ingest_app_from_tree, survey, IngestError};

const COMPONENTS: &str = r##"class ApplicationComponent < Phlex::HTML
  def before_template
    comment { "start" }
  end
end

class Badge < ApplicationComponent
  def initialize(label:, count:)
    @label = label
    @count = count
  end

  def view_template
    span(class: [:badge, nil, "badge_new"], data: { _: "root", count: 3, kind: :new_one }) { @label }
    whitespace
    span { @count }
    b { nil }
    i { :a_b }
    em { 2 }
    span(class: [nil, "lead"]) { "a" }
    span(class: ["x", [nil, "y"], [], "z"]) { "b" }
  end
end

class Page < Phlex::HTML
  def initialize(title:, items:)
    @title = title
    @items = items
  end

  def view_template
    doctype
    html(lang: "en") do
      head { title { @title } }
      body do
        h1(id: "top", hidden: true, translate: false, title: nil, tabindex: -1) { "A <b> & 'q'" }
        input(type: "checkbox", checked: true, value: "a\"<b>")
        ul do
          @items.each do |item|
            li(class: "item") { item }
          end
        end
        p do
          plain "Written: "
          strong { "yes" }
          "not written"
        end
        p { heading }
        render Badge.new(label: "<new>", count: @items.length)
        raw(safe("<hr>"))
      end
    end
  end

  def heading
    "Heading & more"
  end
end

class Links < Phlex::HTML
  def view_template
    a(href: "/x?a=1&b=2&amp;c=3") { "query" }
    a(href: "javascript:alert(1)") { "script" }
    a(href: "&#106;avascript:x") { "decimal" }
    a(href: "java&#x0A;script&colon;x") { "hex and named" }
    a(href: "jav&amp;ascript:x") { "unknown named" }
    a(href: "https://x/?q=\"y\"") { "quote" }
    a(href: :some_path) { "symbol" }
    img(src: "javascript:x", alt: "no src")
    object(data: "javascript:x") { "data" }
    a(to: "javascript:x", from: "/ok", values: "a;javascript:x") { "svg animation" }
    a("x:href" => "javascript:x") { "prefixed" }
    a(data: { href: "javascript:x" }) { "nested" }
  end
end

class Dynamic < Phlex::HTML
  def initialize(values)
    @values = values
  end

  def view_template
    div(class: @values[:klass], id: @values[:id], title: @values[:title], hidden: @values[:hidden], data: @values[:data]) { "d" }
    div(aria: { label: @values[:title], hidden: @values[:hidden] }) { "aria" }
    a(href: @values[:href]) { "link" }
    span(class: ["btn", @values[:extra]]) { "tokens" }
    input(value: @values[:number], disabled: @values[:off])
  end
end

class Panel < Phlex::HTML
  def initialize(title:)
    @title = title
  end

  def view_template
    section(class: "panel") do
      h2 { @title }
      div(class: "body") { yield if block_given? }
    end
  end
end

class Slots < Phlex::HTML
  def view_template
    ul do
      yield(:first)
      yield(:second_one)
    end
  end
end

class Hidden < Phlex::HTML
  def render?
    false
  end

  def view_template
    p { "never" }
  end
end

class Layout < Phlex::HTML
  def view_template
    render Panel.new(title: "P1") do
      p { "inside" }
    end
    render(Panel.new(title: "P2")) { "just text <b>" }
    render Panel.new(title: "P3") do |panel|
      plain panel.class.name
    end
    render Panel.new(title: "P4")
    render Slots.new do |slot|
      li { slot }
    end
    render Hidden.new
    render Panel.new(title: "P5") { "from new" }
    div(class: "shown") { "modifier" } if true
    div(class: "hidden") { "modifier" } unless true
  end
end
"##;

const CALLS: &str = r##"puts Page.new(title: "T & t", items: ["one", "<two>"]).call
puts Page.new(title: "Empty", items: []).call
puts Badge.new(label: :sym_bol, count: 0).call
puts Links.new.call
[
  { klass: "a \"b\" <c>", id: "x", title: "T", hidden: true, data: { _: "root", user_id: 7, nested: { deep: :a_b } }, href: "/x?a=1&b=2", extra: :is_active, number: 1.5, off: false },
  { klass: [:one, nil, ["two", nil]], id: :sym_id, title: nil, hidden: false, data: { "raw-key" => "v", flag: true, off: nil }, href: "&#106;avascript:alert(1)", extra: nil, number: 0, off: nil },
  { klass: nil, id: nil, title: 3, hidden: nil, data: nil, href: "java\tscript:x", extra: ["x", [nil]], number: -2, off: true },
  { klass: [], id: "y", title: "", hidden: true, data: { list: ["a", :b_c] }, href: :some_path, extra: 4, number: nil, off: nil },
].each { |values| puts Dynamic.new(values).call }
puts Layout.new.call
"##;

/// Phlex 2.4.1's output for `CALLS`.
const PHLEX_2: &str = r##"<!doctype html><html lang="en"><head><title>T &amp; t</title></head><body><h1 id="top" hidden tabindex="-1">A &lt;b&gt; &amp; &#39;q&#39;</h1><input type="checkbox" checked value="a&quot;<b>"><ul><li class="item">one</li><li class="item">&lt;two&gt;</li></ul><p>Written: <strong>yes</strong></p><p>Heading &amp; more</p><!-- start --><span class="badge badge_new" data="root" data-count="3" data-kind="new-one">&lt;new&gt;</span> <span>2</span><b></b><i>a_b</i><em>2</em><span class=" lead">a</span><span class="x  y z">b</span><hr></body></html>
<!doctype html><html lang="en"><head><title>Empty</title></head><body><h1 id="top" hidden tabindex="-1">A &lt;b&gt; &amp; &#39;q&#39;</h1><input type="checkbox" checked value="a&quot;<b>"><ul></ul><p>Written: <strong>yes</strong></p><p>Heading &amp; more</p><!-- start --><span class="badge badge_new" data="root" data-count="3" data-kind="new-one">&lt;new&gt;</span> <span>0</span><b></b><i>a_b</i><em>2</em><span class=" lead">a</span><span class="x  y z">b</span><hr></body></html>
<!-- start --><span class="badge badge_new" data="root" data-count="3" data-kind="new-one">sym_bol</span> <span>0</span><b></b><i>a_b</i><em>2</em><span class=" lead">a</span><span class="x  y z">b</span>
<a href="/x?a=1&b=2&amp;c=3">query</a><a>script</a><a>decimal</a><a>hex and named</a><a>unknown named</a><a href="https://x/?q=&quot;y&quot;">quote</a><a href="some-path">symbol</a><img alt="no src"><object data="javascript:x">data</object><a to="javascript:x" from="/ok" values="a;javascript:x">svg animation</a><a x:href="javascript:x">prefixed</a><a data-href="javascript:x">nested</a>
<div class="a &quot;b&quot; <c>" id="x" title="T" hidden data="root" data-user-id="7" data-nested-deep="a-b">d</div><div aria-label="T" aria-hidden>aria</div><a href="/x?a=1&b=2">link</a><span class="btn is-active">tokens</span><input value="1.5">
<div class="one two" id="sym-id" data-raw-key="v" data-flag>d</div><div>aria</div><a>link</a><span class="btn">tokens</span><input value="0">
<div title="3">d</div><div aria-label="3">aria</div><a>link</a><span class="btn x">tokens</span><input value="-2" disabled>
<div id="y" title="" hidden data-list="a b-c">d</div><div aria-label="" aria-hidden>aria</div><a href="some-path">link</a><span class="btn 4">tokens</span><input>
<section class="panel"><h2>P1</h2><div class="body"><p>inside</p></div></section><section class="panel"><h2>P2</h2><div class="body">just text &lt;b&gt;</div></section><section class="panel"><h2>P3</h2><div class="body">Panel</div></section><section class="panel"><h2>P4</h2><div class="body"></div></section><ul><li>first</li><li>second_one</li></ul><section class="panel"><h2>P5</h2><div class="body">from new</div></section><div class="shown">modifier</div>
"##;

/// Phlex 3.0.0.beta2's: an attribute value escapes `<` and `>` too.
const PHLEX_3: &str = r##"<!doctype html><html lang="en"><head><title>T &amp; t</title></head><body><h1 id="top" hidden tabindex="-1">A &lt;b&gt; &amp; &#39;q&#39;</h1><input type="checkbox" checked value="a&quot;&lt;b&gt;"><ul><li class="item">one</li><li class="item">&lt;two&gt;</li></ul><p>Written: <strong>yes</strong></p><p>Heading &amp; more</p><!-- start --><span class="badge badge_new" data="root" data-count="3" data-kind="new-one">&lt;new&gt;</span> <span>2</span><b></b><i>a_b</i><em>2</em><span class="lead">a</span><span class="x y z">b</span><hr></body></html>
<!doctype html><html lang="en"><head><title>Empty</title></head><body><h1 id="top" hidden tabindex="-1">A &lt;b&gt; &amp; &#39;q&#39;</h1><input type="checkbox" checked value="a&quot;&lt;b&gt;"><ul></ul><p>Written: <strong>yes</strong></p><p>Heading &amp; more</p><!-- start --><span class="badge badge_new" data="root" data-count="3" data-kind="new-one">&lt;new&gt;</span> <span>0</span><b></b><i>a_b</i><em>2</em><span class="lead">a</span><span class="x y z">b</span><hr></body></html>
<!-- start --><span class="badge badge_new" data="root" data-count="3" data-kind="new-one">sym_bol</span> <span>0</span><b></b><i>a_b</i><em>2</em><span class="lead">a</span><span class="x y z">b</span>
<a href="/x?a=1&b=2&amp;c=3">query</a><a>script</a><a>decimal</a><a>hex and named</a><a>unknown named</a><a href="https://x/?q=&quot;y&quot;">quote</a><a href="some-path">symbol</a><img alt="no src"><object>data</object><a from="/ok">svg animation</a><a>prefixed</a><a data-href="javascript:x">nested</a>
<div class="a &quot;b&quot; &lt;c&gt;" id="x" title="T" hidden data="root" data-user-id="7" data-nested-deep="a-b">d</div><div aria-label="T" aria-hidden>aria</div><a href="/x?a=1&b=2">link</a><span class="btn is-active">tokens</span><input value="1.5">
<div class="one two" id="sym-id" data-raw-key="v" data-flag>d</div><div>aria</div><a>link</a><span class="btn">tokens</span><input value="0">
<div title="3">d</div><div aria-label="3">aria</div><a>link</a><span class="btn x">tokens</span><input value="-2" disabled>
<div id="y" title="" hidden data-list="a b-c">d</div><div aria-label="" aria-hidden>aria</div><a href="some-path">link</a><span class="btn 4">tokens</span><input>
<section class="panel"><h2>P1</h2><div class="body"><p>inside</p></div></section><section class="panel"><h2>P2</h2><div class="body">just text &lt;b&gt;</div></section><section class="panel"><h2>P3</h2><div class="body">Panel</div></section><section class="panel"><h2>P4</h2><div class="body"></div></section><ul><li>first</li><li>second_one</li></ul><section class="panel"><h2>P5</h2><div class="body"></div></section><div class="shown">modifier</div>
"##;

fn lock(version: &str) -> String {
    format!("GEM\n  remote: https://rubygems.org/\n  specs:\n    phlex ({version})\n\nDEPENDENCIES\n  phlex\n")
}

fn rendered(lock: Option<&str>) -> emit_and_run::Run {
    rendered_with(lock, &[], CALLS)
}

fn rendered_with(lock: Option<&str>, files: &[(&str, &str)], calls: &str) -> emit_and_run::Run {
    let mut app = emit_and_run::empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n")
        .write("app/components/components.rb", COMPONENTS);
    for (path, text) in files {
        app = app.write(path, text);
    }
    if let Some(lock) = lock {
        app = app.write("Gemfile.lock", lock);
    }
    app.run_ruby(calls)
}

/// The rewritten components render what Phlex 2 renders.
#[test]
fn components_render_as_phlex_2_does() {
    let run = rendered(Some(&lock("2.4.1")));
    run.assert_passes();
    assert_eq!(run.stdout, PHLEX_2);
}

/// With Phlex 3 locked, as Phlex 3 renders.
#[test]
fn components_render_as_phlex_3_does() {
    let run = rendered(Some(&lock("3.0.0.beta2")));
    run.assert_passes();
    assert_eq!(run.stdout, PHLEX_3);
}

fn spinel_rendered(lock: &str) -> emit_and_run::Run {
    emit_and_run::empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n")
        .write("app/components/components.rb", COMPONENTS)
        .write("Gemfile.lock", lock)
        .run_spinel(CALLS)
}

/// Compiled by Spinel, the same calls render what Phlex 2 renders.
#[test]
#[ignore = "requires the Spinel toolchain"]
fn components_render_natively_as_phlex_2_does() {
    let run = spinel_rendered(&lock("2.4.1"));
    run.assert_passes();
    assert_eq!(run.stdout, PHLEX_2);
}

/// And what Phlex 3 renders, with Phlex 3 locked.
#[test]
#[ignore = "requires the Spinel toolchain"]
fn components_render_natively_as_phlex_3_does() {
    let run = spinel_rendered(&lock("3.0.0.beta2"));
    run.assert_passes();
    assert_eq!(run.stdout, PHLEX_3);
}

/// Phlex 3 gives a component its content with `with_content`, where
/// Phlex 2 took a block on `new`; the expected output is Phlex 3's.
#[test]
fn with_content_is_the_content_in_phlex_3() {
    let wrapped = "class Wrapped < Phlex::HTML\n  def view_template\n    render Panel.new(title: \"W\").with_content { \"with content\" }\n  end\nend\n";
    let run = rendered_with(Some(&lock("3.0.0.beta2")), &[("app/components/wrapped.rb", wrapped)], "puts Wrapped.new.call\n");
    run.assert_passes();
    assert_eq!(run.stdout, "<section class=\"panel\"><h2>W</h2><div class=\"body\">with content</div></section>\n");
}

const SCHEMA: &str = "ActiveRecord::Schema.define(version: 1) do\n  \
    create_table :articles do |t|\n    t.string :title\n  end\nend\n";

fn tree(files: &[(&str, &str)]) -> HashMap<PathBuf, Vec<u8>> {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec());
    tree.insert(PathBuf::from("app/models/article.rb"), b"class Article < ApplicationRecord\nend\n".to_vec());
    tree.insert(
        PathBuf::from("config/routes.rb"),
        b"Rails.application.routes.draw do\n  resources :articles, only: :index\nend\n".to_vec(),
    );
    for (path, text) in files {
        tree.insert(PathBuf::from(path), text.as_bytes().to_vec());
    }
    tree
}

fn unsupported(gaps: &[IngestError]) -> Vec<String> {
    gaps.iter()
        .filter_map(|g| match g {
            IngestError::Unsupported { file, message } => Some(format!("{file}: {message}")),
            _ => None,
        })
        .collect()
}

fn component(body: &str) -> String {
    format!("class Card < Phlex::HTML\n  def view_template\n{body}\n  end\nend\n")
}

/// Strict ingest refuses the component at the construct it cannot rewrite.
fn refusal(body: &str) -> String {
    let source = component(body);
    let err = ingest_app_from_tree(tree(&[("app/components/card.rb", &source)])).expect_err("refused");
    let text = err.to_string();
    assert!(text.contains("app/components/card.rb"), "{text}");
    text
}

#[test]
fn a_construct_outside_the_subset_is_refused() {
    for (body, wanted) in [
        ("    div(style: @style)", "`style:` value known only at run time"),
        ("    div(**@attributes)", "splat"),
        ("    x = div { \"a\" }", "`div` used as a value"),
        ("    svg { }", "`svg` is not lowered yet"),
        ("    div(onclick: \"x\")", "unsafe attribute name `onclick`"),
        ("    a(href: \"&#xD800;x\")", "invalid code point"),
        ("    div(http: { equiv: \"refresh\" })", "unsafe attribute name `http-equiv`"),
        ("    render Card.new.with_content { }", "`with_content` is Phlex 3's"),
        ("    render Card", "only `render SomeComponent.new(...)`"),
        ("    p { |x| x }", "parameters"),
        ("    [1].each { |i| div { next } }", "`next`"),
        ("    plain(<<~T.strip)\n      x\n    T", "heredoc"),
    ] {
        let text = refusal(body);
        assert!(text.contains("Phlex component: ") && text.contains(wanted), "{body}: {text}");
    }
}

/// A component through `Phlex::SVG` is not lowered yet, nor one through
/// an app base class of it; survey mode records each and keeps going.
#[test]
fn survey_records_each_refused_component() {
    survey::activate();
    let result = ingest_app_from_tree(tree(&[
        ("app/components/icon_base.rb", "class IconBase < Phlex::SVG\nend\n"),
        ("app/components/icon.rb", "class Icon < IconBase\n  def view_template\n    path(d: \"M0\")\n  end\nend\n"),
        ("app/components/card.rb", &component("    div(style: @style)")),
        ("app/components/badge.rb", "class Badge < Phlex::HTML\n  def view_template\n    span { \"x\" }\n  end\nend\n"),
    ]));
    let gaps: Vec<String> = survey::drain()
        .iter()
        .filter_map(|g| match g {
            IngestError::Unsupported { file, message } => Some(format!("{file}: {message}")),
            _ => None,
        })
        .collect();
    result.expect("survey ingest recovers");
    for (file, wanted) in [
        ("icon_base.rb", "renders through `Phlex::SVG`"),
        ("icon.rb", "renders through `Phlex::SVG`"),
        ("card.rb", "`style:`"),
    ] {
        assert!(gaps.iter().any(|g| g.contains(file) && g.contains(wanted)), "{wanted} in {gaps:#?}");
    }
    assert_eq!(gaps.len(), 3, "{gaps:#?}");
}

/// A component reopened in another file is refused at its declaration,
/// not passed through with the reopening's element calls unrewritten.
#[test]
fn a_reopened_component_is_refused_at_its_superclass() {
    let reopening = "class Card\n  def extra\n    div { \"x\" }\n  end\nend\n";
    let err = ingest_app_from_tree(tree(&[("app/components/a_card_ext.rb", reopening), ("app/components/card.rb", &component("    h2 { extra }"))]))
        .expect_err("refused");
    let text = err.to_string();
    assert!(text.contains("app/components/card.rb"), "{text}");
    assert!(text.contains("1:14: Phlex component: `Card` is opened in more than one place"), "{text}");
}

/// A component declared in a test file is refused too: test-file classes
/// join the library classes only later, for analysis.
#[test]
fn a_component_in_a_test_file_is_refused() {
    let test = format!("{}\nclass CardTest < ActiveSupport::TestCase\n  test \"renders\" do\n    assert true\n  end\nend\n", component("    h2 { \"x\" }"));
    let err = ingest_app_from_tree(tree(&[("test/components/card_test.rb", &test)])).expect_err("refused");
    let text = err.to_string();
    assert!(text.contains("test/components/card_test.rb"), "{text}");
    assert!(text.contains("Phlex component: `Card` is declared in a test file"), "{text}");
}

/// A test file's classes keep their superclass as written (`Base`, not
/// `Views::Base`), so it is looked up from the class's namespace: survey
/// mode refuses the component through the base class as well.
#[test]
fn survey_records_a_test_file_component_through_a_relative_base_class() {
    let test = "module Views\n  class Base < Phlex::HTML\n  end\n\n  class Card < Base\n    def view_template\n      h2 { \"x\" }\n    end\n  end\nend\n\nclass CardTest < ActiveSupport::TestCase\n  test \"renders\" do\n    assert true\n  end\nend\n";
    survey::activate();
    let result = ingest_app_from_tree(tree(&[("test/components/card_test.rb", test)]));
    let gaps = unsupported(&survey::drain());
    result.expect("survey ingest recovers");
    for name in ["Views::Base", "Views::Card"] {
        let wanted = format!("Phlex component: `{name}` is declared in a test file");
        assert!(gaps.iter().any(|g| g.contains("card_test.rb") && g.contains(&wanted)), "{wanted} in {gaps:#?}");
    }
    assert_eq!(gaps.len(), 2, "{gaps:#?}");
}

/// A class that does not render through Phlex is left alone.
#[test]
fn an_unrelated_class_is_not_a_component() {
    let presenter = "class ArticlePresenter\n  def html\n    \"<p>x</p>\"\n  end\nend\n";
    ingest_app_from_tree(tree(&[("app/presenters/article_presenter.rb", presenter)])).expect("ingest");
}

/// Modeled, so `ingest::auto_source_gems` never compiles them from source:
/// that is what used to bring in refract's run-time compiler.
#[test]
fn phlex_and_phlex_rails_are_modeled() {
    assert_eq!(fate_of("phlex"), GemFate::Modeled);
    assert_eq!(fate_of("phlex-rails"), GemFate::Modeled);
}
