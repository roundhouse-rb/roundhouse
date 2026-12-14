//! `render json: record.as_json(with_comments: list)` on a model whose own `as_json(options = {})` adds the key the
//! option names: the response is that object, the list written through each record's own `as_json`. lobsters'
//! `/s/:id.json` renders `@story.as_json(with_comments: @comments)` (after setting `@comments` up in the same arm)
//! and served the HTML page.
//! Shared by `emit_and_run::as_json_keyword_call` (ruby) and the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/article_threads_controller_test.rb";

const ARTICLE_AS_JSON: &str = "  def as_json(options = {})\n    keys = [:id, :title, {shout: title.upcase}]\n    if options && options[:with_comments]\n      keys.push(comments: options[:with_comments])\n    end\n\n    json = {}\n    keys.each do |k|\n      if k.is_a?(Symbol)\n        json[k] = send(k)\n      elsif k.is_a?(Hash)\n        json[k.keys.first] = if k.values.first.is_a?(Symbol)\n          send(k.values.first)\n        else\n          k.values.first\n        end\n      end\n    end\n\n    json[:n] = 1\n    json\n  end\n";

const CONTROLLER: &str = "class ArticleThreadsController < ApplicationController\n  def show\n    @article = Article.find(params[:id])\n    @comments = Comment.where(article_id: @article.id)\n    respond_to do |format|\n      format.html { render plain: \"html\" }\n      format.json {\n        @comments = @comments.order(:id)\n        render json: @article.as_json(with_comments: @comments)\n      }\n    end\n  end\n\n  def plain\n    render json: Article.order(:id).to_a\n  end\n\n  def comments\n    render json: Comment.order(:id).to_a\n  end\nend\n";

pub fn app() -> emit_and_run::Overlay {
    base(COMMENT_AS_JSON)
}

/// The same, with a `Comment#as_json` no writer is built for: its records go through the runtime encoder, which
/// escapes as the app's `escape_json_responses` says (off under real-blog's `load_defaults 8.1`).
pub fn app_runtime_comments() -> emit_and_run::Overlay {
    base(COMMENT_AS_JSON_BUILT).write(
        TEST,
        r#"require "test_helper"

class ArticleThreadsControllerTest < ActionDispatch::IntegrationTest
  test "nested records without a writer go through the runtime encoder" do
    Comment.delete_all
    Article.delete_all
    a = Article.create!(title: "Feeds", body: "Body long enough.")
    a.comments.create!(commenter: "bea", body: "<b>one</b>")
    get "/article_threads/#{a.id}.json"
    assert_response :success
    assert_equal %({"id":#{a.id},"title":"Feeds","shout":"FEEDS","comments":[{"commenter":"bea","body":"<b>one</b>"}],"n":1}), response.body
  end
end
"#,
    )
}

/// The same, with the rendering controller escaping its JSON responses itself (`self.escape_json_responses = true`)
/// where the application does not: the nested records' text follows the controller.
pub fn app_runtime_comments_escaped() -> emit_and_run::Overlay {
    base(COMMENT_AS_JSON_BUILT)
        .edit(
            "app/controllers/article_threads_controller.rb",
            "class ArticleThreadsController < ApplicationController\n",
            "class ArticleThreadsController < ApplicationController\n  self.escape_json_responses = true\n\n",
        )
        .write(
            TEST,
            r#"require "test_helper"

class ArticleThreadsControllerTest < ActionDispatch::IntegrationTest
  test "nested records follow the controller's own escaping" do
    Comment.delete_all
    Article.delete_all
    a = Article.create!(title: "Feeds", body: "Body long enough.")
    a.comments.create!(commenter: "bea", body: "<b>one</b>")
    get "/article_threads/#{a.id}.json"
    assert_response :success
    assert_equal %({"id":#{a.id},"title":"Feeds","shout":"FEEDS","comments":[{"commenter":"bea","body":"\\u003cb\\u003eone\\u003c/b\\u003e"}],"n":1}), response.body
  end
end
"#,
        )
}

const COMMENT_AS_JSON: &str = "  def as_json(_options = {})\n    h = super(only: [:commenter, :body])\n    h\n  end\n";

const COMMENT_AS_JSON_BUILT: &str = "  def as_json(_options = {})\n    h = {}\n    h[:commenter] = commenter\n    h[:body] = body\n    h\n  end\n";

fn base(comment_as_json: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/article.rb", "  has_many :comments, dependent: :destroy\n", &format!("  has_many :comments, dependent: :destroy\n\n{ARTICLE_AS_JSON}"))
        .edit("app/models/comment.rb", "  belongs_to :article\n", &format!("  belongs_to :article\n\n{comment_as_json}"))
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/article_threads/plain\", to: \"article_threads#plain\"\n  get \"/article_threads/comments\", to: \"article_threads#comments\"\n  get \"/article_threads/:id\", to: \"article_threads#show\"\n",
        )
        .write("app/controllers/article_threads_controller.rb", CONTROLLER)
        .write(
            TEST,
            r#"require "test_helper"

class ArticleThreadsControllerTest < ActionDispatch::IntegrationTest
  test "an as_json called with an option renders the key it adds" do
    Comment.delete_all
    Article.delete_all
    a = Article.create!(title: "Feeds", body: "Body long enough.")
    a.comments.create!(commenter: "bea", body: "one")
    a.comments.create!(commenter: "cal", body: "two")
    get "/article_threads/#{a.id}.json"
    assert_response :success
    assert_equal %({"id":#{a.id},"title":"Feeds","shout":"FEEDS","comments":[{"commenter":"bea","body":"one"},{"commenter":"cal","body":"two"}],"n":1}), response.body
    get "/article_threads/plain"
    assert_equal %([{"id":#{a.id},"title":"Feeds","shout":"FEEDS","n":1}]), response.body
  end
end
"#,
        )
}
