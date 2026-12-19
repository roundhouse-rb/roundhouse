//! The call form of the tag helper, `tag(:meta, property: "…")`, renders as the builder's `tag.meta(…)` does.
//! It stayed a bare `tag(…)` send that nothing defined, and its markup was escaped as text.
//! Rails writes `<br />` for the call form and the builder `<br>`; the test reads only what both write.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const CONTROLLER: &str = "class ProbesController < ApplicationController\n  def show\n  end\nend\n";

#[test]
fn tag_call_form_in_a_view_writes_the_element_unescaped() {
    emit_and_run::real_blog()
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write(
            "app/views/probes/show.html.erb",
            "<%= tag(:meta, property: \"og:title\", content: \"A & B\") %>\n<%= tag(:link, rel: \"canonical\", href: \"/x\") %>\n",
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
  test "tag(:meta, opts) is an element, not escaped text" do
    get "/probes/show"
    assert_response :success
    assert_includes response.body, '<meta property="og:title" content="A &amp; B"'
    assert_includes response.body, '<link rel="canonical" href="/x"'
    refute_includes response.body, "&lt;meta"
  end
end
"##,
        )
        .run_test("test/controllers/probes_controller_test.rb")
        .assert_passes();
}

/// A computed options argument, the legacy `open` flag and an app's own `tag` helper are not the builder's shapes:
/// they must not be lowered to markup that drops the options or reads them as content.
#[test]
fn tag_call_form_leaves_shapes_the_builder_does_not_read_alone() {
    let (emitted, _errors) = emit_and_run::real_blog()
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write(
            "app/helpers/tag_helper.rb",
            "module TagHelper\n  def tag(name, *rest)\n    \"override\"\n  end\nend\n",
        )
        .write(
            "app/views/probes/show.html.erb",
            "<%= tag(:link, {rel: \"x\"}) %>\n",
        )
        .write(
            "app/views/probes/computed.html.erb",
            "<% opts = {rel: \"x\"} %><%= tag(:link, opts) %>\n",
        )
        .write(
            "app/views/probes/legacy.html.erb",
            "<%= tag(:div, {class: \"a\"}, true) %>\n",
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"probes/show\", to: \"probes#show\", as: :probe\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let read = |name: &str| std::fs::read_to_string(emitted.join(format!("app/views/probes/{name}.rb"))).expect(name);
    // The app's own `tag` owns the call, so it is not written as an element.
    assert!(!read("show").contains("<link"), "{}", read("show"));
    // Computed options and the legacy `open` argument stay a `tag(...)` call rather than markup missing them.
    assert!(read("computed").contains("tag("), "{}", read("computed"));
    assert!(read("legacy").contains("tag("), "{}", read("legacy"));
}
