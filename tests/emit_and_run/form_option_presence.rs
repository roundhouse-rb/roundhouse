//! `x.presence` / `x.present?` / `x.blank?` in a form field's arguments. An
//! output tag grounds them in the runtime's predicates; a field's options
//! reached the emit as written, and Spinel, which has no Object#presence,
//! raised NoMethodError on a nil column (#2971). The other helpers that write
//! their markup inline (`link_to`, `submit_tag`, …) are grounded with them.

use roundhouse::project::BuildTarget;

use super::emit_and_run;

const FORM: &str = r#"<%= form_with model: @article do |form| %>
  <%= form.text_field :title, value: (@article.title.presence || "unknown"), placeholder: @article.body.presence %>
  <%= form.text_area :body, value: @article.body.presence || "none", data: { state: @article.body.presence || "bare" } %>
  <%= form.label :title, @article.title.presence || "Heading" %>
  <%= form.label :body, class: (@article.body.blank? ? "empty" : "full") do %>Body<% end %>
  <%= form.hidden_field :title, value: @article.title.present? ? "yes" : "no", id: "flag" %>
  <%= form.email_field :title, id: "mail", disabled: @article.title.blank? %>
  <%= form.select :title, [["One", "1"]], { include_blank: true }, { class: @article.title.presence || "plain" } %>
  <%= form.submit @article.title.presence || "Go" %>
<% end %>
<%= link_to "Read", "/read", title: @article.title.presence || "untitled" %>
<%= label_tag :q, @article.title.presence || "Search" %>
<%= button_tag @article.title.presence || "Press", disabled: @article.persisted?.blank? %>
<%= submit_tag @article.title.presence || "Send" %>
"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/probes\", to: \"probes#show\"\n",
        )
        .write("app/controllers/probes_controller.rb", "class ProbesController < ApplicationController\n  def show\n    @article = Article.new(title: params[:title], body: params[:title])\n  end\nend\n")
        .write("app/views/probes/show.html.erb", FORM)
        .write(
            "test/controllers/probes_controller_test.rb",
            r#"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "a nil column falls back" do
    get "/probes"
    assert_response :success
    assert_includes response.body, "value=\"unknown\""
    assert_not_includes response.body, "placeholder="
    assert_includes response.body, "data-state=\"bare\""
    assert_includes response.body, ">Heading</label>"
    assert_includes response.body, "class=\"empty\""
    assert_includes response.body, "value=\"no\""
    assert_includes response.body, "disabled=\"disabled\""
    assert_includes response.body, "class=\"plain\""
    assert_includes response.body, "value=\"Go\""
    assert_includes response.body, "title=\"untitled\""
    assert_includes response.body, ">Search</label>"
    assert_includes response.body, ">Press</button>"
    assert_includes response.body, "value=\"Send\""
  end

  test "a present column is used" do
    get "/probes?title=Tea"
    assert_response :success
    assert_includes response.body, "value=\"Tea\""
    assert_includes response.body, "placeholder=\"Tea\""
    assert_includes response.body, "data-state=\"Tea\""
    assert_includes response.body, ">Tea</label>"
    assert_includes response.body, "class=\"full\""
    assert_includes response.body, "value=\"yes\""
    assert_equal 1, response.body.scan("disabled=").length
    assert_includes response.body, "title=\"Tea\""
    assert_includes response.body, "class=\"Tea\""
  end
end
"#,
        )
}

#[test]
fn a_form_fields_presence_options_render_as_in_rails_on_ruby() {
    app().run_test("test/controllers/probes_controller_test.rb").assert_passes();
}

#[test]
fn a_form_fields_presence_options_are_grounded_on_spinel() {
    let (emitted, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let view = std::fs::read_to_string(emitted.join("app/views/probes/show.rb")).expect("the view");
    for raw in [".presence", ".present?", ".blank?"] {
        let left: Vec<&str> = view.lines().filter(|l| l.replace(&format!("ActiveSupport{raw}"), "").contains(raw)).collect();
        assert!(left.is_empty(), "{raw}: {left:#?}");
    }
}

/// An app class that answers `blank?` itself is asked, as Rails asks it.
#[test]
fn a_class_s_own_blank_answers_in_a_field_option() {
    assert_own_blank_answers("class Draft\n  def blank?\n    true\n  end\nend\n", "@draft.blank?");
}

#[test]
fn a_class_side_blank_answers_in_a_field_option() {
    assert_own_blank_answers("class Draft\n  def self.blank?\n    true\n  end\nend\n", "Draft.blank?");
}

fn assert_own_blank_answers(draft: &str, call: &str) {
    app()
        .write("app/models/draft.rb", draft)
        .write("app/controllers/probes_controller.rb", "class ProbesController < ApplicationController\n  def show\n    @article = Article.new\n    @draft = Draft.new\n  end\nend\n")
        .write("app/views/probes/show.html.erb", &format!("<%= form_with model: @article do |form| %><%= form.text_field :title, value: ({call} ? \"own\" : \"other\") %><% end %>\n"))
        .write(
            "test/controllers/probes_controller_test.rb",
            "require \"test_helper\"\n\nclass ProbesControllerTest < ActionDispatch::IntegrationTest\n  test \"own blank\" do\n    get \"/probes\"\n    assert_includes response.body, \"value=\\\"own\\\"\"\n  end\nend\n",
        )
        .run_test("test/controllers/probes_controller_test.rb")
        .assert_passes();
}
