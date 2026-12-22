//! The call form of the tag helper, `tag(:meta, property: "…")`, renders through the runtime's `ViewHelpers.tag`.
//! It stayed a bare `tag(…)` send that nothing defined, and its markup was escaped as text.
//! Rails writes the call form as one self-closed element (`<br />`, `<div class="a" />`), whatever the options:
//! a computed Hash, keys that are not literal Symbols, a `class:` Hash, nested `data:`, and the legacy `open` flag.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const CONTROLLER: &str = "class ProbesController < ApplicationController\n  def show\n  end\nend\n";

#[test]
fn tag_call_form_in_a_view_writes_the_element_unescaped() {
    emit_and_run::real_blog()
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write(
            "app/views/probes/show.html.erb",
            r##"<%= tag(:meta, property: "og:title", content: "A & B") %>
<%= tag(:link, rel: "canonical", href: "/x") %>
<%= tag(:br) %>
<%= tag(:div, class: "a") %>
<% opts = { rel: "x" } %><%= tag(:link, opts) %>
<%= tag(:link, {"href" => "/s"}) %>
<% key = :src %><%= tag(:img, {key => "/l.png"}) %>
<%= tag(:div, class: {active: true, hidden: false}) %>
<%= tag(:div, data: {controller: "menu"}) %>
<% k = :controller %><%= tag(:div, data: {k => "dyn"}) %>
<% classes = {on: true, off: false} %><%= tag(:div, class: classes) %>
<%= tag(:div, {class: "o"}, true) %>
<% hostile = {title: raw("\" onmouseover=alert(1) x=\""), class: {raw("a\"b") => true}, data: {x: raw("p\"q")}} %><%= tag(:div, hostile) %>
"##,
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"probes/show\", to: \"probes#show\", as: :probe\n",
        )
        .write(
            "test/controllers/probes_controller_test.rb",
            r##"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "tag(:name, opts) is a self-closed element, as Rails writes it" do
    get "/probes/show"
    assert_response :success
    body = response.body
    [
      '<meta property="og:title" content="A &amp; B" />',
      '<link rel="canonical" href="/x" />',
      "<br />",
      '<div class="a" />',
      '<link rel="x" />',
      '<link href="/s" />',
      '<img src="/l.png" />',
      '<div class="active" />',
      '<div data-controller="menu" />',
      '<div data-controller="dyn" />',
      '<div class="on" />',
      '<div class="o">',
      '<div title="&quot; onmouseover=alert(1) x=&quot;" class="a&quot;b" data-x="p&quot;q" />',
    ].each { |markup| assert_includes body, markup }
    refute_includes body, "&lt;"
    refute_includes body, "</div>"
  end
end
"##,
        )
        .run_test("test/controllers/probes_controller_test.rb")
        .assert_passes();
}

/// An app's own `tag` helper owns the call: the page shows what it returns, not an element.
#[test]
fn an_app_defined_tag_helper_owns_the_call() {
    emit_and_run::real_blog()
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write(
            "app/helpers/tag_helper.rb",
            "module TagHelper\n  def tag(name, *rest)\n    \"override\"\n  end\nend\n",
        )
        .write("app/views/probes/show.html.erb", "<%= tag(:link, {rel: \"x\"}) %>\n")
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"probes/show\", to: \"probes#show\", as: :probe\n",
        )
        .write(
            "test/controllers/probes_controller_test.rb",
            r##"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "the app's tag helper is what the call reaches" do
    get "/probes/show"
    assert_response :success
    assert_includes response.body, "override"
    refute_includes response.body, '<link rel="x"'
  end
end
"##,
        )
        .run_test("test/controllers/probes_controller_test.rb")
        .assert_passes();
}

/// The fourth, legacy `escape` argument is not honored by `ViewHelpers.tag`, so that spelling is not lowered to it:
/// it stays a `tag(...)` call rather than double-escaping the value it meant to leave alone.
#[test]
fn the_legacy_escape_argument_is_left_as_written() {
    let (emitted, _errors) = emit_and_run::real_blog()
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write(
            "app/views/probes/show.html.erb",
            "<%= tag(:input, {value: \"&amp;\"}, false, false) %>\n",
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"probes/show\", to: \"probes#show\", as: :probe\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let view = std::fs::read_to_string(emitted.join("app/views/probes/show.rb")).expect("view");
    assert!(!view.contains("ViewHelpers.tag"), "{view}");
}
