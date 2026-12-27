//! A model that writes its own `to_param` (#1907): every URL the app makes for it is filled with that.
//!
//! The answers are Rails 8.1.4's for the same tests, interpolating the loaded fixture ids so the
//! same assertions hold whether fixtures use sequential ids (strict targets / Spinel) or
//! `ActiveRecord::FixtureSet.identify` (CRuby / Rails).

use super::emit_and_run;

const CONTROLLER: &str = r##"class ProbesController < ApplicationController
  def show
    @article = Article.find(params.expect(:id))
    @comment = @article.comments.first
  end

  def hop
    @article = Article.find(params.expect(:id))
    redirect_to @article
  end

  def leap
    @article = Article.find(params.expect(:id))
    redirect_to edit_article_path(@article)
  end
end
"##;

/// A helper given a local, an ivar and an id, `link_to`, both forms and a nested `button_to`.
const VIEW: &str = r##"<% rec = @article %>
<p>a:<%= article_path(rec) %></p>
<p>b:<%= rec.to_param %></p>
<p>c:<%= link_to "x", article_path(rec) %></p>
<p>d:<%= link_to "y", @article %></p>
<p>e:<%= edit_article_path(@article) %></p>
<p>f:<%= article_comments_path(@article) %></p>
<p>g:<%= article_path(@article.id) %></p>
<%= form_with(model: @article) do |form| %>
<%= form.submit "s" %>
<% end %>
<%= form_with(model: [@article, Comment.new]) do |form| %>
<%= form.text_field :commenter %>
<%= form.submit "c" %>
<% end %>
<% @article.comments.each do |comment| %>
<p>h:<%= article_comment_path(@article, comment) %></p>
<%= button_to "D", [comment.article, comment], method: :delete %>
<% end %>
"##;

const PROBES_TEST: &str = r##"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  setup do
    @article = articles(:one)
    @comment = comments(:one)
  end

  test "views fill the segment with to_param" do
    get probe_url(@article.id)
    assert_response :success
    assert_includes response.body, "<p>a:/articles/s-#{@article.id}</p>"
    assert_includes response.body, "<p>b:s-#{@article.id}</p>"
    assert_includes response.body, "<p>c:<a href=\"/articles/s-#{@article.id}\">x</a></p>"
    assert_includes response.body, "<p>d:<a href=\"/articles/s-#{@article.id}\">y</a></p>"
    assert_includes response.body, "<p>e:/articles/s-#{@article.id}/edit</p>"
    assert_includes response.body, "<p>f:/articles/s-#{@article.id}/comments</p>"
    assert_includes response.body, "<p>g:/articles/#{@article.id}</p>"
    assert_includes response.body, "<p>h:/articles/s-#{@article.id}/comments/#{@comment.id}</p>"
    assert_includes response.body, "action=\"/articles/s-#{@article.id}\""
    assert_includes response.body, "action=\"/articles/s-#{@article.id}/comments\""
    assert_includes response.body, "action=\"/articles/s-#{@article.id}/comments/#{@comment.id}\""
  end

  test "redirects fill the segment with to_param" do
    get hop_url(@article.id)
    assert_redirected_to article_url(@article)
  end

  test "a helper in a redirect fills to_param too" do
    get leap_url(@article.id)
    assert_redirected_to edit_article_url(@article)
  end
end
"##;

const ARTICLES_TEST: &str = r##"require "test_helper"

class ArticlesControllerTest < ActionDispatch::IntegrationTest
  test "create redirects to the record's to_param" do
    post articles_url, params: { article: { body: "A sufficiently long body for validation.", title: "New Title" } }
    assert_redirected_to article_url(Article.last)
  end
end
"##;

const COMMENTS_TEST: &str = r##"require "test_helper"

class CommentsControllerTest < ActionDispatch::IntegrationTest
  setup do
    @article = articles(:one)
  end

  test "create redirects to the parent's to_param" do
    post article_comments_url(@article.id), params: { comment: { commenter: "Test", body: "A test comment." } }
    assert_redirected_to article_url(@article)
  end
end
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def to_param\n    \"s-#{id}\"\n  end\n\n",
        )
        .edit(
            "config/routes.rb",
            "  root ",
            "  get \"/probe/:id\", to: \"probes#show\", as: :probe\n  get \"/hop/:id\", to: \"probes#hop\", as: :hop\n  get \"/leap/:id\", to: \"probes#leap\", as: :leap\n  root ",
        )
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write("app/views/probes/show.html.erb", VIEW)
        .write("test/controllers/probes_controller_test.rb", PROBES_TEST)
        .write("test/controllers/articles_controller_test.rb", ARTICLES_TEST)
        .write("test/controllers/comments_controller_test.rb", COMMENTS_TEST)
}

/// [`app`] whose models render nothing in a callback, for Swift, whose callbacks cannot raise.
pub fn without_broadcasts() -> emit_and_run::Overlay {
    app()
        .edit("app/models/article.rb", "  broadcasts_to ->(_article) { \"articles\" }, inserts_by: :prepend\n", "")
        .edit("app/models/comment.rb", "  broadcasts_to ->(comment) { \"article_#{comment.article_id}_comments\" }, target: \"comments\"\n", "")
        .edit(
            "app/models/comment.rb",
            "  after_create_commit { article.broadcast_replace_to(\"articles\") rescue nil }\n  after_destroy_commit { article.broadcast_replace_to(\"articles\") rescue nil }\n",
            "",
        )
}
