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

/// Phlex 3 keeps a `with_content` block on the component, so a later
/// `call` renders it, and the component's own `with_content` is the one
/// that runs; `rerenderable: true` lets it render again, once.
const KEPT: &str = r##"class Stubborn < Phlex::HTML
  def with_content(&block)
    self
  end

  def view_template
    div { yield if block_given? }
  end
end

class Kept < Phlex::HTML
  def view_template
    render Stubborn.new.with_content { "never" }
  end
end
"##;

#[test]
fn phlex_3_keeps_a_content_block_and_renders_again_when_asked() {
    let calls = r##"panel = Panel.new(title: "R").with_content { "kept" }
puts panel.call(rerenderable: true)
puts panel.call
begin
  panel.call
rescue Phlex::DoubleRenderError => e
  puts e.message
end
puts Kept.new.call
"##;
    let run = rendered_with(Some(&lock("3.0.0.beta2")), &[("app/components/kept.rb", KEPT)], calls);
    run.assert_passes();
    assert_eq!(
        run.stdout,
        "<section class=\"panel\"><h2>R</h2><div class=\"body\">kept</div></section>\n".repeat(2)
            + "You can't render a Panel more than once. To render a component more than once, pass `rerenderable: true` to `call` each time you render it.\n<div></div>\n"
    );
}

/// Each a case a review found the rewrite got wrong, rendered by Phlex
/// 2.4.1 and 3.0.0.beta2 alike: a `render` that renders nothing under a
/// modifier `if`, an empty `plain` under one, a local an element block
/// declares, an attribute value whose method writes, an element named
/// like a class method, `_` under a `data-` key, a `Date`, `private`
/// helpers kept private, `role:` and `lang:` without a value, a block
/// ending in an app's own `each`, an object that only answers `iso8601`,
/// and `plain(false)` and `raw(safe(1))`, which Phlex raises on; a
/// component of `::Phlex::HTML` with a `before_template` in each branch of
/// an `if`, an element block left by `return`, an attribute that raises
/// with and without a block, and a second `call`; a method named like an
/// element from an included module, a rooted `::Tiny`, a
/// `Set` as tokens, an attribute named like a placeholder, and `_1` in a
/// content block.
const REVIEWED: &str = r##"class Quiet < Phlex::HTML
  def render?
    false
  end

  def view_template
    plain "never"
  end
end

class Reviewed < Phlex::HTML
  def initialize(stamp:)
    @stamp = stamp
  end

  def self.title
    "class method"
  end

  def view_template
    section { render Quiet.new if true }
    div { plain "" if true }
    div { word = "inside"; word }
    plain word
    div(title: heading) { "body" }
    title { "Heading" }
    div(:"data-" => { _: "label" })
    time(datetime: @stamp)
    helper
    other
    role = "note"
    span(role:, lang:) { "short" }
    plain nil
    raw(safe("<hr>"))
    div { self.each { nil } }
  end

  def each
    yield
    "tail"
  end

  def lang
    "de"
  end

  def word
    "outside"
  end

  def heading
    span { "first" }
    "T"
  end

  private def helper
    em { "helper" }
  end

  private

  def other
    strong { "other" }
  end
end

class Stamped
  def iso8601
    "a\" onmouseover=\"x"
  end
end

class Odd < Phlex::HTML
  def initialize(value)
    @value = value
  end

  def view_template
    div(title: @value)
  end
end

class Strict < Phlex::HTML
  def initialize(kind)
    @kind = kind
  end

  def view_template
    if @kind == 1
      plain @kind == 1 ? false : "x"
    else
      raw(safe(@kind))
    end
  end
end

class Absolute < ::Phlex::HTML
  def initialize(value)
    @value = value
  end

  if true
    def before_template
      comment { "before" }
      super
    end
  else
    def before_template
      comment { "never" }
      super
    end
  end

  def view_template
    early
    plain "|"
    begin
      div(class: "a", title: @value)
    rescue ArgumentError
    end
    begin
      span(title: @value) { "never" }
    rescue ArgumentError
    end
    plain "tail"
  end

  def early
    div { return }
  end
end

module Titled
  def title
    "Heading"
  end
end

class Tiny < Phlex::HTML
  def view_template
    i { "tiny" }
  end
end

class Mixed < Phlex::HTML
  include Titled

  def view_template
    div { title }
    render ::Tiny.new
  end
end

class Tokens < Phlex::HTML
  def initialize(set)
    @set = set
  end

  def view_template
    div(class: @set, data: { tags: @set }) { "set" }
    span(class: ["a", @set]) { "nested" }
    div("data-__PHLEX_VALUE__" => @set) { "named" }
  end
end

class Numbered < Phlex::HTML
  def view_template
    render(Panel.new(title: "N")) { _1.class.name }
  end
end
"##;

const REVIEWED_CALLS: &str = r##"reviewed = Reviewed.new(stamp: Date.new(2024, 1, 2))
puts reviewed.call
puts reviewed.respond_to?(:helper)
puts reviewed.respond_to?(:other)
begin
  Odd.new(Stamped.new).call
  puts "written"
rescue ArgumentError
  puts "refused"
end
[1, 2].each do |kind|
  begin
    Strict.new(kind).call
    puts "written"
  rescue ArgumentError
    puts "refused"
  end
end
puts Absolute.new(Stamped.new).call
quiet = Quiet.new
quiet.call
begin
  quiet.call
  puts "again"
rescue Phlex::DoubleRenderError
  puts "twice"
end
puts Mixed.new.call
puts Tokens.new(Set[:one, :two_x]).call
puts Numbered.new.call
"##;

const REVIEWED_OUTPUT: &str = r##"<section></section><div></div><div>inside</div>outside<span>first</span><div title="T">body</div><title>Heading</title><div data-="label"></div><time datetime="2024-01-02"></time><em>helper</em><strong>other</strong><span role="note" lang="de">short</span><hr><div>tail</div>
false
false
refused
refused
refused
<!-- before --><div></div>|<div></div><span>tail
twice
<div>Heading</div><i>tiny</i>
<div class="one two-x" data-tags="one two-x">set</div><span class="a one two-x">nested</span><div data-__PHLEX_VALUE__="one two-x">named</div>
<section class="panel"><h2>N</h2><div class="body">Panel</div></section>
"##;

#[test]
fn reviewed_cases_render_as_phlex_does() {
    for version in ["2.4.1", "3.0.0.beta2"] {
        let run = rendered_with(Some(&lock(version)), &[("app/components/reviewed.rb", REVIEWED)], REVIEWED_CALLS);
        run.assert_passes();
        assert_eq!(run.stdout, REVIEWED_OUTPUT, "Phlex {version}");
    }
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
    refusal_of(&component(body))
}

fn refusal_of(source: &str) -> String {
    let err = ingest_app_from_tree(tree(&[("app/components/card.rb", source)])).expect_err("refused");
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
        ("    a(href: [])", "no tokens given to the reference attribute `href`"),
        ("    img(srcset: [\"a.png 1x\"])", "joins with commas"),
        ("    img(srcset: @srcset)", "`srcset:` value known only at run time on `img`"),
        ("    div(title: \"old\", title: nil)", "the attribute `title` given twice"),
        ("    __phlex_attr_1 = 1\n    div { __phlex_attr_1 }", "`__phlex_`"),
        ("    plain <<~T\n      x\n    T", "heredoc"),
        ("    div { <<~T }\n      x\n    T", "heredoc"),
        ("    div(title: <<~T)\n      x\n    T", "heredoc"),
        ("    render String.new(\"x\")", "only `render SomeComponent.new(...)`"),
        ("    span(title:)", "`title` used as a value"),
        ("    div(data: { label: \"old\", label: nil })", "the key `label` given twice in a nested Hash"),
        ("    self.div { \"x\" }", "`self.div` is not lowered yet"),
    ] {
        let text = refusal(body);
        assert!(text.contains("Phlex component: ") && text.contains(wanted), "{body}: {text}");
    }
}

/// Refused at the class: an `around_template` the synthesized render
/// would not call, a heredoc default whose body a copied parameter list
/// drops, a `def` inside a call other than a visibility, a `format_object`
/// the synthesized text writer would not call, and an app that opens
/// `Phlex::HTML` itself, with or without a component.
#[test]
fn a_component_outside_the_subset_is_refused_at_its_class() {
    for (source, wanted) in [
        (
            "class Card < Phlex::HTML\n  def around_template\n    plain \"a\"\n    yield\n  end\n\n  def view_template\n    div { \"x\" }\n  end\nend\n",
            "overrides `around_template`",
        ),
        (
            "class Card < Phlex::HTML\n  def view_template(text = <<~TXT)\n    hello\n  TXT\n    plain text\n  end\nend\n",
            "heredoc",
        ),
        (
            "class Card < Phlex::HTML\n  memoize def view_template\n    div { \"x\" }\n  end\nend\n",
            "`memoize def view_template` is not lowered yet",
        ),
        (
            "module Phlex\n  class HTML\n    def helper\n      1\n    end\n  end\nend\n\nclass Card < Phlex::HTML\n  def view_template\n    div { \"x\" }\n  end\nend\n",
            "the app opens `Phlex::HTML` itself",
        ),
        (
            "class Card < Phlex::HTML\n  def view_template\n    raw(safe(@html))\n  end\n\n  def safe(html)\n    html.to_s\n  end\nend\n",
            "the component's own `safe`",
        ),
        (
            "class Card < Phlex::HTML\n  def view_template\n    div { \"a\" }\n  end\n\n  def view_template\n    div { \"b\" }\n  end\nend\n",
            "`view_template` defined twice",
        ),
        (
            "class Card < Phlex::HTML\n  def view_template\n    div { 1.5 }\n  end\n\n  def format_object(value)\n    value.round.to_s\n  end\nend\n",
            "overrides `format_object`",
        ),
        (
            "module Phlex\n  class HTML < Phlex::SGML\n    def view_template\n      div { \"x\" }\n    end\n  end\nend\n",
            "the app opens `Phlex::HTML` itself, which is not lowered yet",
        ),
    ] {
        let text = refusal_of(source);
        assert!(text.contains("Phlex component: ") && text.contains(wanted), "{source}: {text}");
    }
}

/// Refused where what a call is depends on code elsewhere: a Phlex name
/// a class-body branch defines or a subclass overrides, a constructor
/// whose constant resolves to a plain class that shadows a component, and
/// (Phlex 2) a block given to a component's `new` (also written
/// `Card::new`) outside Phlex's `render` (a component's own `render` is an
/// ordinary method), which Phlex keeps as the content; and (Phlex 3) a
/// component's own `with_content` that is not seen to give back the
/// component.
#[test]
fn a_call_that_depends_on_code_elsewhere_is_refused() {
    for (source, wanted) in [
        (
            "class Card < Phlex::HTML\n  if ENV[\"X\"]\n    def title\n      \"custom\"\n    end\n  end\n\n  def view_template\n    title { \"Heading\" }\n  end\nend\n",
            "`title` is defined in a branch of a class-body `if`",
        ),
        (
            "class Base < Phlex::HTML\n  def view_template\n    title { \"base\" }\n  end\nend\n\nclass Child < Base\n  def title\n    plain \"child\"\n  end\nend\n",
            "`title` is defined in `Child`, which inherits this method",
        ),
        (
            "class Panel < Phlex::HTML\nend\n\nmodule Views\n  class Panel < String\n  end\n\n  class Card < Phlex::HTML\n    def view_template\n      render Panel.new(\"x\")\n    end\n  end\nend\n",
            "only `render SomeComponent.new(...)`",
        ),
        (
            "class Card < Phlex::HTML\n  def view_template\n    div { \"x\" }\n  end\nend\n\nclass Builder\n  def build\n    Card.new { \"content\" }\n  end\nend\n",
            "`Card.new` is given a block, which Phlex 2 keeps as the content",
        ),
        (
            "class Card < Phlex::HTML\n  def view_template\n    div { \"x\" }\n  end\nend\n\nclass Builder\n  def build\n    Card::new { \"content\" }.call\n  end\nend\n",
            "`Card.new` is given a block, which Phlex 2 keeps as the content",
        ),
        (
            "class Panel < Phlex::HTML\n  def view_template\n    div { yield }\n  end\nend\n\nclass Card < Phlex::HTML\n  def render(panel)\n    plain panel.call\n  end\n\n  def view_template\n    render Panel.new { \"body\" }\n  end\nend\n",
            "`Panel.new` is given a block, which Phlex 2 keeps as the content",
        ),
    ] {
        let text = refusal_of(source);
        assert!(text.contains("Phlex component: ") && text.contains(wanted), "{source}: {text}");
    }
    // Phlex 3: `render` renders what a component's own `with_content`
    // returns, which is the component only when that is seen.
    let source = "class Panel < Phlex::HTML\n  def with_content(&block)\n    \"text\"\n  end\n\n  def view_template\n    div { \"x\" }\n  end\nend\n\nclass Card < Phlex::HTML\n  def view_template\n    render Panel.new.with_content { \"body\" }\n  end\nend\n";
    let v3 = lock("3.0.0.beta2");
    let err = ingest_app_from_tree(tree(&[("app/components/card.rb", source), ("Gemfile.lock", &v3)])).expect_err("refused");
    assert!(err.to_string().contains("`Panel#with_content` is the app's own"), "{err}");
}

/// Phlex 3 writes an object that answers `to_h` under a `data:` key as
/// nested attributes, as it does a Hash (rendered by Phlex 3.0.0.beta2).
#[test]
fn phlex_3_writes_an_object_with_to_h_as_nested_attributes() {
    let source = "class Meta\n  def to_h\n    { label: \"ok\", \"the_id\" => 3 }\n  end\nend\n\nclass Box < Phlex::HTML\n  def view_template\n    div(data: { meta: Meta.new, x: \"y\" }) { \"in\" }\n  end\nend\n";
    let run = rendered_with(Some(&lock("3.0.0.beta2")), &[("app/components/box.rb", source)], "puts Box.new.call\n");
    run.assert_passes();
    assert_eq!(run.stdout, "<div data-meta-label=\"ok\" data-meta-the_id=\"3\" data-x=\"y\">in</div>\n");
}

/// A component through `Phlex::SVG` is not lowered yet, nor one through
/// an app base class of it; survey mode records each and keeps going,
/// and leaves out what builds on a refused one: a subclass, whose
/// inherited hook keeps its Phlex calls, and a component that renders it.
#[test]
fn survey_records_each_refused_component() {
    survey::activate();
    let result = ingest_app_from_tree(tree(&[
        ("app/components/icon_base.rb", "class IconBase < Phlex::SVG\nend\n"),
        ("app/components/icon.rb", "class Icon < IconBase\n  def view_template\n    path(d: \"M0\")\n  end\nend\n"),
        ("app/components/card.rb", &component("    div(style: @style)")),
        ("app/components/badge.rb", "class Badge < Phlex::HTML\n  def view_template\n    span { \"x\" }\n  end\nend\n"),
        ("app/components/bad_base.rb", "class BadBase < Phlex::HTML\n  def before_template\n    svg { }\n  end\nend\n"),
        ("app/components/child.rb", "class Child < BadBase\n  def view_template\n    div { \"x\" }\n  end\nend\n"),
        ("app/components/shows.rb", "class Shows < Phlex::HTML\n  def view_template\n    render Icon.new\n  end\nend\n"),
    ]));
    let gaps: Vec<String> = survey::drain()
        .iter()
        .filter_map(|g| match g {
            IngestError::Unsupported { file, message } => Some(format!("{file}: {message}")),
            _ => None,
        })
        .collect();
    let app = result.expect("survey ingest recovers");
    // The one left is lowered: its template appends to the output buffer.
    let badge = app.library_classes.iter().find(|c| c.name.0.as_str() == "Badge").expect("Badge");
    let template = badge.methods.iter().find(|m| m.name.as_str() == "view_template").expect("view_template");
    assert!(format!("{:?}", template.body).contains("__phlex_out"), "{:?}", template.body);
    assert!(app.library_classes.iter().any(|c| c.name.0.as_str() == "Phlex::HTML"), "the synthesized base");
    for (file, wanted) in [
        ("icon_base.rb", "renders through `Phlex::SVG`"),
        ("icon.rb", "renders through `Phlex::SVG`"),
        ("card.rb", "`style:`"),
        ("bad_base.rb", "`svg` is not lowered yet"),
        ("child.rb", "its base class `BadBase` is not lowered"),
        ("shows.rb", "it renders `Icon`, which is not lowered"),
    ] {
        assert!(gaps.iter().any(|g| g.contains(file) && g.contains(wanted)), "{wanted} in {gaps:#?}");
    }
    assert_eq!(gaps.len(), 6, "{gaps:#?}");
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

/// A library class's parent is already resolved, so an unrelated class of the same name in its namespace is not taken.
#[test]
fn survey_keeps_a_library_components_resolved_parent() {
    let base = "module A\n  class B < Phlex::HTML\n  end\nend\n";
    let unrelated = "module Ns\n  module A\n    class B\n    end\n  end\nend\n";
    // A construct the rewrite refuses, so the survey shows `Ns::Card` was taken for a component.
    let card = "module Ns\n  class Card < ::A::B\n    def view_template\n      svg { }\n    end\n  end\nend\n";
    survey::activate();
    let result = ingest_app_from_tree(tree(&[
        ("app/components/a/b.rb", base),
        ("app/models/ns/a/b.rb", unrelated),
        ("app/components/ns/card.rb", card),
    ]));
    let gaps = unsupported(&survey::drain());
    result.expect("survey ingest recovers");
    assert!(gaps.iter().any(|g| g.contains("ns/card.rb") && g.contains("Phlex component: ") && g.contains("`svg`")), "{gaps:#?}");
    assert!(!gaps.iter().any(|g| g.contains("`Ns::A::B`")), "{gaps:#?}");
}

/// However long the chain of app base classes, a component is found and
/// lowered through the same walk.
#[test]
fn a_long_chain_of_base_classes_is_lowered() {
    let mut source = String::from("class Base0 < Phlex::HTML\nend\n");
    for i in 1..=70 {
        source.push_str(&format!("class Base{i} < Base{}\nend\n", i - 1));
    }
    source.push_str("class Card < Base70\n  def view_template\n    div { \"x\" }\n  end\nend\n");
    ingest_app_from_tree(tree(&[("app/components/card.rb", &source)])).expect("lowered");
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
