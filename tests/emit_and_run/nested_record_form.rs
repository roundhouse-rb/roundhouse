//! `form_with model: [parent, record]` where the record is a local, not
//! a `Class.new`: Rails' `polymorphic_path` names the nested helper from
//! every element (`article_comment_path(article, comment)`), picks the
//! member route with PATCH for a persisted record and the collection
//! route with POST for a new one, and names the fields after the record.
//! The array used to reach the plain-record lowering whole, which asked
//! the Array for `persisted?` and `id` and named the helper after the
//! view directory (`comment_path`), while `check` stayed clean. An
//! explicit `url:` replaces only the action, as Rails does. A scope symbol
//! ahead of a parent (`[:admin, article, comment]`) is one more segment of
//! the helper's name, and takes no argument. The expected values are
//! ActionPack 8.1.4's answers.

use super::nested_record_form_app::*;
use super::emit_and_run;

const TEST: &str = r##"require "test_helper"

# The emitted assert_select checks only a selector's last compound and
# reads an Integer second argument as "at least one", so the form tags
# are matched whole.
class NestedRecordFormsControllerTest < ActionDispatch::IntegrationTest
  test "a new record posts to the nested collection" do
    article = articles(:one)
    get article_url(article)
    assert_response :success
    assert_includes response.body, "<form class=\"nested-record\" action=\"/articles/#{article.id}/comments\" accept-charset=\"UTF-8\" method=\"post\">\n  <input type=\"text\""
  end

  test "a persisted record patches its nested member" do
    article = articles(:one)
    comment = comments(:one)
    get article_url(article)
    assert_response :success
    assert_includes response.body, "<form class=\"nested-record\" action=\"/articles/#{article.id}/comments/#{comment.id}\" accept-charset=\"UTF-8\" method=\"post\"><input type=\"hidden\" name=\"_method\" value=\"patch\" />"
    assert_includes response.body, "value=\"#{comment.body}\" name=\"comment[body]\" id=\"comment_body\""
  end

  test "an explicit url replaces the action and keeps the record's method" do
    article = articles(:one)
    get article_url(article)
    assert_response :success
    assert_includes response.body, "<form class=\"nested-url\" action=\"/articles/#{article.id}\" accept-charset=\"UTF-8\" method=\"post\"><input type=\"hidden\" name=\"_method\" value=\"patch\" />"
  end

  test "an html: action or enctype keeps its slot and takes the form's own value" do
    article = articles(:one)
    get article_url(article)
    assert_response :success
    assert_includes response.body, "<form class=\"over\" action=\"/articles/#{article.id}\" enctype=\"multipart/form-data\" accept-charset=\"UTF-8\" method=\"post\">"
  end

  test "the caller's attributes lead in slice order, then enctype, action and method" do
    article = articles(:one)
    get article_url(article)
    assert_response :success
    assert_includes response.body, "<form id=\"ordered-form\" class=\"ordered\" data-turbo=\"false\" title=\"t\" enctype=\"multipart/form-data\" action=\"/articles/#{article.id}\" accept-charset=\"UTF-8\" method=\"post\">"
  end
end
"##;

#[test]
fn a_nested_record_form_targets_the_nested_member_or_collection() {
    app()
        .write("test/controllers/nested_record_forms_controller_test.rb", TEST)
        .run_test("test/controllers/nested_record_forms_controller_test.rb")
        .assert_passes();
}

/// `[:admin, parent_article, comment]`: the scope names the helper with the parent's model, not its local's spelling,
/// `admin_article_comment_path(parent_article, comment)`.
#[test]
fn a_scope_ahead_of_a_parent_names_the_nested_helper() {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do\n",
            "  namespace :admin do\n    resources :articles do\n      resources :comments, only: [:create, :update]\n    end\n  end\n  resources :articles do\n",
        )
        .write(
            "app/views/comments/_admin_form.html.erb",
            "<%= form_with model: [:admin, parent_article, comment], class: \"admin-form\" do |form| %>\n  <%= form.text_field :body %>\n<% end %>\n",
        )
        .edit(
            "app/views/articles/show.html.erb",
            "<h3 class=\"text-lg font-semibold mb-2\">Add a Comment</h3>\n",
            "<h3 class=\"text-lg font-semibold mb-2\">Add a Comment</h3>\n<%= render \"comments/admin_form\", parent_article: @article, comment: Comment.new(article: @article) %>\n<%= render \"comments/admin_form\", parent_article: @article, comment: @article.comments.first %>\n",
        )
        .write(
            "test/controllers/admin_nested_forms_controller_test.rb",
            r##"require "test_helper"

class AdminNestedFormsControllerTest < ActionDispatch::IntegrationTest
  test "a scope ahead of a parent routes the new and the saved record" do
    article = articles(:one)
    comment = comments(:one)
    get article_url(article)
    assert_response :success
    assert_includes response.body, "<form class=\"admin-form\" action=\"/admin/articles/#{article.id}/comments\" accept-charset=\"UTF-8\" method=\"post\">\n  <input type=\"text\""
    assert_includes response.body, "<form class=\"admin-form\" action=\"/admin/articles/#{article.id}/comments/#{comment.id}\" accept-charset=\"UTF-8\" method=\"post\"><input type=\"hidden\" name=\"_method\" value=\"patch\" />"
  end
end
"##,
        )
        .run_test("test/controllers/admin_nested_forms_controller_test.rb")
        .assert_passes();
}
