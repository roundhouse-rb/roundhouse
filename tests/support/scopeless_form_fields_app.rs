//! A scope-less `form_with url:` (lobsters' search form) as Rails 8.1.4 renders it: a `radio_button` is named bare
//! (`what`, not `[what]`), and a field's options given as `{ … }.merge(cond ? {} : { … })` are all applied, a key one
//! branch leaves out dropped as a nil option is. Shared by `emit_and_run::scopeless_form_fields` (ruby) and
//! `spinel_toolchain::scopeless_form_fields` (the Spinel lane); the expected tags are Rails' own.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/scopeless_forms_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/views/articles/index.html.erb",
            "<%= turbo_stream_from \"articles\" %>\n",
            r#"<%= turbo_stream_from "articles" %>
<% q = params[:q].to_s %>
<% what = params[:what].to_s == "comments" ? :comments : :stories %>
<%= form_with url: '/search', method: :get, class: "search-form" do |f| %>
<%= f.text_field "q", { aria: { label: "Search query" }, value: q, size: 40, autocapitalize: :off, type: "search" }.merge(q.present? ? {} : { :autofocus => "autofocus" }) %>
<%= f.text_field "t", {}.merge(q.present? ? {placeholder: "first"} : {}).merge(what == :comments ? {} : {placeholder: "last"}) %>
<%= f.radio_button "what", "stories", checked: what == :stories %>
<%= f.radio_button "what", "comments", checked: what == :comments %>
<% end %>
"#,
        )
        .write(
            TEST,
            r#"require "test_helper"

class ScopelessFormsControllerTest < ActionDispatch::IntegrationTest
  test "a scope-less form's fields are Rails'" do
    get articles_url(q: "hello", what: "comments")
    assert_response :success
    assert_includes response.body, %(<input aria-label="Search query" value="hello" size="40" autocapitalize="off" type="search" name="q" id="q" />)
    assert_includes response.body, %(<input type="radio" value="stories" name="what" id="what_stories" />)
    assert_includes response.body, %(<input type="radio" value="comments" checked="checked" name="what" id="what_comments" />)
    assert_includes response.body, %(<input placeholder="first" type="text" name="t" id="t" />)
    get articles_url
    assert_includes response.body, %(<input aria-label="Search query" value="" size="40" autocapitalize="off" type="search" autofocus="autofocus" name="q" id="q" />)
    assert_includes response.body, %(<input type="radio" value="stories" checked="checked" name="what" id="what_stories" />)
    assert_includes response.body, %(<input placeholder="last" type="text" name="t" id="t" />)
  end
end
"#,
        )
}
