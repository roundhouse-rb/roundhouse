//! #1746, #1759: whose `current_page?` / `stylesheet_link_tag` a call runs where the app defines one. The expected
//! bodies are Rails 8.1.4's.

use super::emit_and_run;

const PAGE: &str = "<%= current_page?(\"/plain/show\") %>";
const LINK: &str = "<link rel=\"stylesheet\" href=\"/assets/theme.css\" />";

fn controller(name: &str, body: &str) -> String {
    format!("class {name}Controller < ApplicationController\n{body}end\n")
}

/// `own` has a `helper_method` of each name, `con` a concern's `current_page?`, `kid` is `con`'s subclass, `plain` has none.
fn scoped() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"own/show\", to: \"own#show\"\n  get \"own/other\", to: \"own#other\"\n  get \"con/show\", to: \"con#show\"\n  get \"kid/show\", to: \"kid#show\"\n  get \"plain/show\", to: \"plain#show\"\n  get \"plain/other\", to: \"plain#other\"\n",
        )
        .write(
            "app/controllers/own_controller.rb",
            &controller(
                "Own",
                "  layout \"own\"\n  helper_method :current_page?, :stylesheet_link_tag\n\n  def show\n  end\n\n  def other\n    render \"plain/special\"\n  end\n\n  private\n\n  def current_page?(path)\n    \"own\"\n  end\n\n  def stylesheet_link_tag(name)\n    \"own:\" + name\n  end\n",
            ),
        )
        .write(
            "app/controllers/concerns/paging.rb",
            "module Paging\n  extend ActiveSupport::Concern\n\n  included do\n    helper_method :current_page?\n  end\n\n  def current_page?(path)\n    \"con\"\n  end\nend\n",
        )
        .write("app/controllers/con_controller.rb", &controller("Con", "  include Paging\n  layout false\n\n  def show\n  end\n"))
        .write("app/controllers/kid_controller.rb", "class KidController < ConController\n  def show\n  end\nend\n")
        .write(
            "app/controllers/plain_controller.rb",
            &controller("Plain", "  layout \"plain\"\n\n  def show\n  end\n\n  def other\n    render \"own/special\"\n  end\n"),
        )
        .write("app/helpers/theme_helper.rb", "module ThemeHelper\n  def theme\n    stylesheet_link_tag(\"theme\")\n  end\n\n  def own_theme\n    stylesheet_link_tag(\"theme\")\n  end\n\n  def outer_theme\n    theme\n  end\nend\n")
        .write("app/views/layouts/own.html.erb", &format!("[{PAGE}|<%= yield %>]"))
        .write("app/views/layouts/plain.html.erb", &format!("(<%= render \"shared/nav\" %>|{PAGE}|<%= yield %>)"))
        .write("app/views/shared/_nav.html.erb", &format!("nav:{PAGE}"))
        .write("app/views/own/show.html.erb", &format!("{PAGE},<%= stylesheet_link_tag(\"theme\") %>,<%= own_theme %>"))
        .write("app/views/own/special.html.erb", PAGE)
        .write("app/views/con/show.html.erb", PAGE)
        .write("app/views/kid/show.html.erb", PAGE)
        .write("app/views/plain/show.html.erb", &format!("{PAGE},<%= stylesheet_link_tag(\"theme\") %>,<%= outer_theme %>"))
        .write("app/views/plain/special.html.erb", PAGE)
}

#[test]
fn each_template_runs_what_its_controllers_have() {
    let test = format!(
        r#"require "test_helper"

class HelperOverridesControllerTest < ActionDispatch::IntegrationTest
  def body_of(path)
    get path
    response.body.delete("\n").gsub(/-[0-9a-f]{{8}}\.css/, ".css")
  end

  test "each controller's templates" do
    assert_equal "[own|own,own:theme,own:theme]", body_of("/own/show")
    assert_equal "[own|own]", body_of("/own/other")
    assert_equal "con", body_of("/con/show")
    assert_equal "con", body_of("/kid/show")
    assert_equal '(nav:true|true|true,{LINK},{LINK})', body_of("/plain/show")
    assert_equal "(nav:false|false|false)", body_of("/plain/other")
  end
end
"#
    );
    scoped().write("test/controllers/helper_overrides_controller_test.rb", &test).run_test("test/controllers/helper_overrides_controller_test.rb").assert_passes();
}

/// `own_theme` is reached only from the overriding controller, through a default argument and through `method(:own_theme)`.
#[test]
fn a_default_argument_and_a_method_reference_are_calls() {
    for (through, page) in [
        ("def via(value = own_page)\n    value.to_s\n  end", "own_page"),
        ("def via\n    [\"x\"].map(&method(:own_page)).join\n  end", "own_page(word)"),
    ] {
        let app = scoped()
            .write("app/helpers/page_helper.rb", &format!("module PageHelper\n  {through}\n\n  def {page}\n    current_page?(\"/own/show\")\n  end\nend\n"))
            .write("app/views/own/special.html.erb", "x")
            .write("app/views/own/show.html.erb", "<%= via %>");
        let errors = app.check_errors();
        assert!(!errors.iter().any(|e| e.contains("current_page?")), "{through}: {errors:?}");
    }
}

/// One call, run by a controller that has its own method and by one that doesn't.
#[test]
fn a_call_only_some_requests_answer_with_the_apps_is_refused() {
    let refused = |app: emit_and_run::Overlay, at: &str, name: &str| {
        let errors = app.check_errors();
        assert!(errors.iter().any(|e| e.contains(&format!("{name} not supported")) && e.contains("some of the requests")), "{at}: {errors:?}");
    };
    refused(scoped().write("app/views/own/special.html.erb", "<%= render \"shared/nav\" %>").write("app/views/own/show.html.erb", "<%= render \"shared/nav\" %>"), "a partial", "current_page?");
    refused(scoped().edit("app/controllers/own_controller.rb", "layout \"own\"", "layout \"plain\""), "a layout", "current_page?");
    refused(scoped().edit("app/controllers/own_controller.rb", "plain/special", "plain/show"), "a template", "current_page?");
    refused(scoped().write("app/views/own/special.html.erb", "x").edit("app/views/own/show.html.erb", "own_theme", "theme"), "a helper", "stylesheet_link_tag");
}

const OWN_LINK: &str = "  def stylesheet_link_tag(name, options = {})\n    \"<own>\" + name.to_s\n  end\n";

fn linked(helper: &str, module: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/views/articles/index.html.erb", "<%= turbo_stream_from \"articles\" %>\n", "<%= turbo_stream_from \"articles\" %>\n<p id=\"view\"><%= stylesheet_link_tag \"theme\" %></p>\n<p id=\"helper\"><%= theme %></p>\n<p id=\"text\"><%= \"#{stylesheet_link_tag(\"theme\")}!\" %></p>\n")
        .write("app/helpers/look_helper.rb", helper)
        .write("app/helpers/theme_helper.rb", "module ThemeHelper\n  def theme\n    stylesheet_link_tag(\"theme\")\n  end\nend\n")
        .write("app/models/style_override.rb", module)
        .write("app/models/style_outer.rb", "module StyleOuter\n  include StyleOverride\nend\n")
}

const LINKED_TEST: &str = r#"require "test_helper"

class LinkedControllerTest < ActionDispatch::IntegrationTest
  test "the app's own answers the view and the helper" do
    get articles_url
    assert_response :success
    assert_select "p#view", "<own>theme"
    assert_select "p#helper", "<own>theme"
    assert_select "p#text", "<own>theme!"
  end
end
"#;

/// A helper module's own, and one it includes, includes through another module, or prepends: Rails escapes the String.
#[test]
fn a_helper_modules_own_answers_a_view_and_a_helper() {
    let module = format!("module StyleOverride\n{OWN_LINK}end\n");
    for helper in [
        format!("module LookHelper\n{OWN_LINK}end\n"),
        "module LookHelper\n  include StyleOverride\nend\n".to_string(),
        "module LookHelper\n  include StyleOuter\nend\n".to_string(),
        "module LookHelper\n  prepend StyleOverride\n\n  def look\n    1\n  end\nend\n".to_string(),
    ] {
        linked(&helper, &module)
            .write("test/controllers/linked_controller_test.rb", LINKED_TEST)
            .run_test("test/controllers/linked_controller_test.rb")
            .assert_passes();
    }
}

/// Rails calls the app's; the emitted call would reach nothing, or Action View's.
#[test]
fn a_helper_module_defining_it_without_a_def_is_refused() {
    let module = format!("module StyleOverride\n{OWN_LINK}end\n");
    for helper in [
        "module LookHelper\n  define_method(:stylesheet_link_tag) { |name| name }\nend\n",
        "module LookHelper\n  %w[stylesheet_link_tag other].each { |n| define_method(n) { |name| name } }\nend\n",
        "module LookHelper\n  delegate :stylesheet_link_tag, to: :Article\nend\n",
        "module LookHelper\n  prepend StyleOverride\n\n  def stylesheet_link_tag(name)\n    name\n  end\nend\n",
    ] {
        let errors = linked(helper, &module).check_errors();
        assert!(errors.iter().any(|e| e.contains("stylesheet_link_tag not supported")), "{helper}: {errors:?}");
    }
    let errors = scoped()
        .write("app/models/page_matching.rb", "module PageMatching\n  def current_page?(path)\n    path\n  end\nend\n")
        .edit("app/controllers/plain_controller.rb", "  layout \"plain\"\n", "  layout \"plain\"\n  helper PageMatching\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("current_page? not supported") && e.contains("`helper` call")), "{errors:?}");
}

/// `extend` gives the module's methods to the module alone: the `def self.x` runs the app's, a view's call Action View's.
#[test]
fn an_extended_modules_method_answers_only_the_class_side() {
    let extended = linked(
        "module LookHelper\n  extend StyleOverride\n\n  def self.build\n    stylesheet_link_tag(\"theme\")\n  end\n\n  def look\n    LookHelper.build\n  end\nend\n",
        // Through a module the extended one includes: `extend` gives its ancestors too.
        "module StyleOverride\n  include StyleBase, StyleLost\nend\n",
    )
    .write("app/helpers/concerns/style_base.rb", &format!("module StyleBase\n{OWN_LINK}end\n"))
    .write("app/helpers/concerns/style_lost.rb", "module StyleLost\n  def lost\n    1\n  end\nend\n");
    extended
        .edit("app/views/articles/index.html.erb", "<%= theme %>", "<%= look %>")
        .write(
            "test/controllers/linked_controller_test.rb",
            "require \"test_helper\"\n\nclass LinkedControllerTest < ActionDispatch::IntegrationTest\n  test \"extend\" do\n    get articles_url\n    assert_select \"p#view link[rel=stylesheet]\", 1\n    assert_select \"p#helper\", \"<own>theme\"\n  end\nend\n",
        )
        .run_test("test/controllers/linked_controller_test.rb")
        .assert_passes();
}

/// A class's own through `prepend` or `define_method` is what its bare call reaches, for `tag` as for the link.
#[test]
fn a_class_that_prepends_or_generates_the_method_keeps_its_calls() {
    let module = format!("module StyleOverride\n{OWN_LINK}\n  def tag(*names)\n    \"t\"\n  end\nend\n");
    linked("module LookHelper\nend\n", &module)
        .write("app/models/badge.rb", "class Badge\n  prepend StyleOverride\n\n  def styled\n    stylesheet_link_tag(\"theme\") + tag(:br)\n  end\nend\n")
        .write("app/models/medal.rb", "class Medal\n  define_method(:stylesheet_link_tag) do |name|\n    \"made:\" + name\n  end\n\n  def styled\n    stylesheet_link_tag(\"theme\")\n  end\nend\n")
        .write(
            "test/models/badge_test.rb",
            "require \"test_helper\"\n\nclass BadgeTest < ActiveSupport::TestCase\n  test \"own\" do\n    assert_equal \"<own>themet\", Badge.new.styled\n    assert_equal \"made:theme\", Medal.new.styled\n  end\nend\n",
        )
        .run_test("test/models/badge_test.rb")
        .assert_passes();
}

/// Any name's: a template and another helper reach what a helper module prepends, or includes through another module.
#[test]
fn a_helper_module_answers_with_what_it_prepends_or_includes_through_another() {
    emit_and_run::real_blog()
        .write("app/models/near_name.rb", "module NearName\n  def near_name\n    \"near\"\n  end\nend\n")
        .write("app/models/far_name.rb", "module FarName\n  def far_name\n    \"far\"\n  end\nend\n")
        .write("app/models/between.rb", "module Between\n  include FarName\nend\n")
        .write("app/helpers/names_helper.rb", "module NamesHelper\n  include Between\n  prepend NearName\n\n  def both_names\n    near_name + far_name\n  end\nend\n")
        .edit(
            "app/views/articles/index.html.erb",
            "<%= turbo_stream_from \"articles\" %>\n",
            "<%= turbo_stream_from \"articles\" %>\n<p id=\"names\"><%= near_name %>,<%= far_name %>,<%= both_names %></p>\n",
        )
        .write(
            "test/controllers/names_controller_test.rb",
            "require \"test_helper\"\n\nclass NamesControllerTest < ActionDispatch::IntegrationTest\n  test \"names\" do\n    get articles_url\n    assert_select \"p#names\", \"near,far,nearfar\"\n  end\nend\n",
        )
        .run_test("test/controllers/names_controller_test.rb")
        .assert_passes();
}
