//! `redirect_to @article` is Rails' `article_url(@article)`, whose `:id`
//! is `@article.to_param`. The polymorphic rewrite projected the record
//! to `@article.id`, so a model with its own `to_param` redirected to
//! the bare id, and `article_path(@article)` written in a controller did
//! the same.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def to_param\n    \"#{id}-post\"\n  end\n",
        )
        .edit("app/controllers/articles_controller.rb", "only: %i[ show edit update destroy ]", "only: %i[ show edit update destroy back ]")
        .edit(
            "app/controllers/articles_controller.rb",
            "  def edit\n  end\n",
            "  def edit\n  end\n\n  def back\n    redirect_to article_path(@article)\n  end\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/back/:id\" => \"articles#back\"\n")
}

#[test]
fn a_redirect_to_a_record_fills_its_segment_with_to_param() {
    app()
        .run_ruby(
            r##"ActionController::Base.allow_forgery_protection = false
def request(method, path, body = "")
  Main.run_rack(
    "REQUEST_METHOD" => method, "PATH_INFO" => path, "QUERY_STRING" => "",
    "CONTENT_TYPE" => "application/x-www-form-urlencoded", "CONTENT_LENGTH" => body.bytesize.to_s,
    "HTTP_ACCEPT" => "text/html", "rack.input" => StringIO.new(body)
  )
end
def location(response)
  response[1].find { |k, _| k.downcase == "location" }&.last.to_s
end
created = request("POST", "/articles", "article%5Btitle%5D=First&article%5Bbody%5D=A+body+long+enough+to+save.")
article = Article.last
raise "create: #{created[0]} #{location(created)}" unless location(created).end_with?("/articles/#{article.id}-post")
updated = request("PATCH", "/articles/#{article.to_param}", "article%5Btitle%5D=Second")
raise "update: #{updated[0]} #{location(updated)}" unless location(updated).end_with?("/articles/#{article.id}-post")
back = request("GET", "/back/#{article.id}")
raise "back: #{back[0]} #{location(back)}" unless location(back).end_with?("/articles/#{article.id}-post")
puts "redirect to_param passed"
"##,
        )
        .assert_passes();
}

const SLUG_TEST: &str = r#"require "test_helper"

class SlugsControllerTest < ActionDispatch::IntegrationTest
  test "a record's route helper takes its to_param" do
    article = Article.create!(title: "Slugged", body: "A body long enough to save.")
    assert_equal "/articles/#{article.id}-post", article_path(article)
    post articles_url, params: { article: { title: "Next", body: "Another body long enough." } }
    assert_redirected_to article_url(Article.last)
  end
end
"#;

/// A test body's route helper takes a record's `to_param` as the controller's redirect does: the test projection
/// read `id`, so `article_path(article)` was `/articles/1`, and the stock controller tests' `assert_redirected_to
/// article_url(@article)` would expect the bare id the controller no longer redirects to.
#[test]
fn a_test_body_route_helper_takes_to_param() {
    app()
        .write("test/controllers/slugs_controller_test.rb", SLUG_TEST)
        .run_tests(&[
            "test/controllers/slugs_controller_test.rb",
            "test/controllers/articles_controller_test.rb",
            "test/controllers/comments_controller_test.rb",
        ])
        .assert_passes();
}

const ELSEWHERE_TEST: &str = r#"require "test_helper"

class ElsewhereControllerTest < ActionDispatch::IntegrationTest
  test "a namespaced redirect takes the record's to_param" do
    article = Article.create!(title: "Slugged", body: "A body long enough to save.")
    patch admin_article_url(article)
    assert_redirected_to "http://www.example.com/admin/articles/#{article.id}-post"
    assert_redirected_to admin_article_url(article)
  end

  test "a polymorphic redirect through another controller's as: route takes the record's to_param" do
    article = Article.create!(title: "Slugged", body: "A body long enough to save.")
    comment = article.comments.create!(commenter: "c", body: "A comment.")
    get "/notes/#{comment.id}/jump"
    assert_redirected_to "http://www.example.com/notes/#{comment.id}-note"
    assert_redirected_to comment_url(comment)
  end
end
"#;

/// A helper whose controller does not name its model (`namespace :admin`, or `as: :comment` on `PagesController`)
/// still fills `:id` from the record's `to_param`: the segment table read the model off the controller alone, so
/// `admin_article_url(@article)` and `redirect_to @comment` kept the bare id while a test's `comment_url(comment)`
/// took the `to_param`.
#[test]
fn a_helper_on_another_controller_takes_to_param() {
    app()
        .edit(
            "app/models/comment.rb",
            "  validates :body, presence: true\n",
            "  validates :body, presence: true\n\n  def to_param\n    \"#{id}-note\"\n  end\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  namespace :admin do\n    resources :articles, only: [:show, :update]\n  end\n  get \"/notes/:id\" => \"pages#comment\", as: :comment\n  get \"/notes/:id/jump\" => \"pages#jump\"\n",
        )
        .write(
            "app/controllers/admin/articles_controller.rb",
            "class Admin::ArticlesController < ApplicationController\n  def show\n    @article = Article.find(params.expect(:id))\n    render plain: @article.title\n  end\n\n  def update\n    @article = Article.find(params.expect(:id))\n    redirect_to admin_article_url(@article)\n  end\nend\n",
        )
        .write(
            "app/controllers/pages_controller.rb",
            "class PagesController < ApplicationController\n  def comment\n    @comment = Comment.find(params.expect(:id))\n    render plain: @comment.body\n  end\n\n  def jump\n    @comment = Comment.find(params.expect(:id))\n    redirect_to @comment\n  end\nend\n",
        )
        .write("test/controllers/elsewhere_controller_test.rb", ELSEWHERE_TEST)
        .run_tests(&["test/controllers/elsewhere_controller_test.rb"])
        .assert_passes();
}

/// Every emitted file under `dir` whose path names a test, with its text.
fn test_files(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).expect("readdir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            test_files(&path, out);
        } else if path.to_string_lossy().contains("test") && !path.to_string_lossy().ends_with(".map") {
            if let Ok(text) = std::fs::read_to_string(&path) {
                out.push((path.display().to_string(), text));
            }
        }
    }
}

/// A strict target's controller fills a segment with the record's `to_param` (#1907), so its tests must too, or the
/// stock `assert_redirected_to article_url(@article)` expects a URL its controller never redirects to.
#[test]
fn a_strict_targets_tests_fill_the_segment_as_its_controllers_do() {
    for target in [roundhouse::project::BuildTarget::Typescript, roundhouse::project::BuildTarget::Python] {
        let (emitted, errors) = app().emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:#?}");
        let mut tests = Vec::new();
        test_files(&emitted, &mut tests);
        let helpers: Vec<&(String, String)> = tests.iter().filter(|(_, text)| text.contains("article_path")).collect();
        assert!(!helpers.is_empty(), "{target:?}: no emitted test calls `article_path`");
        for (path, text) in helpers {
            assert!(text.contains("to_param"), "{target:?}: {path} sends `id` where its controller sends `to_param`:\n{text}");
        }
    }
}

const HELPER_IVAR_TEST: &str = r#"require "test_helper"

class HelperIvarsControllerTest < ActionDispatch::IntegrationTest
  def load_article
    @article = articles(:one)
  end

  test "an ivar a helper method assigns fills the segment" do
    load_article
    patch article_url(@article), params: { article: { title: "Renamed" } }
    assert_redirected_to article_url(@article)
  end
end
"#;

/// An ivar a test helper method assigns fills a strict target's segment with its `to_param` too: nothing types that
/// ivar, so its name says it is a record, where it would reach `article_path` whole.
#[test]
fn a_strict_targets_untyped_test_record_fills_the_segment_with_to_param() {
    for target in [roundhouse::project::BuildTarget::Typescript, roundhouse::project::BuildTarget::Python] {
        let (emitted, errors) = app().write("test/controllers/helper_ivars_controller_test.rb", HELPER_IVAR_TEST).emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:#?}");
        let mut tests = Vec::new();
        test_files(&emitted, &mut tests);
        let (path, text) = tests
            .iter()
            .find(|(path, _)| path.contains("helper_ivars_controller"))
            .unwrap_or_else(|| panic!("{target:?}: no emitted helper-ivars test in {:?}", tests.iter().map(|(p, _)| p).collect::<Vec<_>>()));
        let args: Vec<&str> = text
            .match_indices("article_path(")
            .filter(|(at, _)| !text[..*at].ends_with('_'))
            .map(|(at, m)| {
                let rest = &text[at + m.len()..];
                let mut depth = 0;
                let end = rest
                    .char_indices()
                    .find(|&(_, c)| {
                        depth += match c { '(' => 1, ')' => -1, _ => 0 };
                        depth < 0
                    })
                    .map_or(rest.len(), |(i, _)| i);
                &rest[..end]
            })
            .collect();
        assert_eq!(args.len(), 2, "{target:?}: {path} calls `article_path` twice:\n{text}");
        for arg in args {
            assert!(arg.ends_with(".to_param()"), "{target:?}: {path} passes `article_path({arg})`, not its `to_param`:\n{text}");
        }
    }
}

const ADMIN_TEST: &str = r#"require "test_helper"

class AdminArticlesControllerTest < ActionDispatch::IntegrationTest
  setup do
    @admin_article = Admin::Article.create!(title: "Loaded", body: "A body long enough to save.")
  end

  test "a namespaced model's redirect takes its to_param" do
    article = Admin::Article.create!(title: "Slugged", body: "A body long enough to save.")
    patch admin_article_url(article)
    assert_redirected_to "http://www.example.com/admin/articles/#{article.id}-admin"
    assert_redirected_to admin_article_url(article)
  end

  test "a scaffold ivar" do
    patch admin_article_url(@admin_article)
    assert_redirected_to "http://www.example.com/admin/articles/#{@admin_article.id}-admin"
    assert_redirected_to admin_article_url(@admin_article)
  end
end
"#;

/// A namespaced model with its own `to_param` (`Admin::Article`) fills its namespaced route's segment with it: the
/// segment table looked the model up as `AdminArticle`, so the controller redirected to the bare id while the test
/// projection, which reads the record's type, sent `to_param`.
#[test]
fn a_namespaced_models_redirect_takes_to_param() {
    emit_and_run::real_blog()
        .write(
            "app/models/admin/article.rb",
            "class Admin::Article < ApplicationRecord\n  self.table_name = \"articles\"\n\n  def to_param\n    \"#{id}-admin\"\n  end\nend\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  namespace :admin do\n    resources :articles, only: [:show, :update]\n  end\n",
        )
        .write(
            "app/controllers/admin/articles_controller.rb",
            "class Admin::ArticlesController < ApplicationController\n  def show\n    @article = Admin::Article.find(params.expect(:id))\n    render plain: @article.title\n  end\n\n  def update\n    @article = Admin::Article.find(params.expect(:id))\n    redirect_to admin_article_url(@article)\n  end\nend\n",
        )
        .write("test/controllers/admin_articles_controller_test.rb", ADMIN_TEST)
        .run_tests(&["test/controllers/admin_articles_controller_test.rb", "test/controllers/articles_controller_test.rb"])
        .assert_passes();
}

const BLOG_POST_TEST: &str = r#"require "test_helper"

class BlogPostsControllerTest < ActionDispatch::IntegrationTest
  test "a multiword model's redirect through an as: route takes its to_param" do
    post = BlogPost.create!(title: "Slugged")
    get "/posts/#{post.id}/jump"
    assert_redirected_to "http://www.example.com/posts/#{post.id}-blog"
    assert_redirected_to blog_post_url(post)
  end

  def load_post
    @blog_post = BlogPost.create!(title: "Loaded")
  end

  test "an untyped ivar" do
    load_post
    get "/posts/#{@blog_post.id}/jump"
    assert_redirected_to "http://www.example.com/posts/#{@blog_post.id}-blog"
    assert_redirected_to blog_post_url(@blog_post)
  end
end
"#;

/// A multiword model (`BlogPost`) named by an `as:` route on another controller fills the segment with its own
/// `to_param`: the segment table tried only `page` and the helper's last word `post`, so the controller redirected
/// to the bare id while the test projection sent `to_param`.
#[test]
fn a_multiword_models_as_route_takes_to_param() {
    blog_post_app()
        .write("test/controllers/blog_posts_controller_test.rb", BLOG_POST_TEST)
        .run_tests(&["test/controllers/blog_posts_controller_test.rb", "test/controllers/articles_controller_test.rb"])
        .assert_passes();
}

/// A multiword model with its own `to_param` (`BlogPost`), named by an `as:` route on another controller, whose
/// controller redirects to a record of it.
fn blog_post_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"comments\", force: :cascade do |t|\n",
            "  create_table \"blog_posts\", force: :cascade do |t|\n    t.string \"title\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"comments\", force: :cascade do |t|\n",
        )
        .write(
            "app/models/blog_post.rb",
            "class BlogPost < ApplicationRecord\n  def to_param\n    \"#{id}-blog\"\n  end\nend\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/posts/:id\" => \"pages#show\", as: :blog_post\n  get \"/posts/:id/jump\" => \"pages#jump\"\n",
        )
        .write(
            "app/controllers/pages_controller.rb",
            "class PagesController < ApplicationController\n  def show\n    @blog_post = BlogPost.find(params.expect(:id))\n    render plain: @blog_post.title\n  end\n\n  def jump\n    @blog_post = BlogPost.find(params.expect(:id))\n    redirect_to @blog_post\n  end\nend\n",
        )
}

/// A strict target's controller fills `:id` with the record's own `to_param`, so the helper it calls takes a String
/// there, a multiword model's `as:` route included: the two read one lookup, or a String parameter is handed an Integer.
#[test]
fn a_strict_targets_helper_takes_the_to_param_its_controller_passes() {
    for (target, helper, controller, [signature, call]) in [
        (
            roundhouse::project::BuildTarget::Typescript,
            "app/route_helpers.ts",
            "app/controllers/pages_controller.ts",
            ["export function blog_post_path(id: string)", "RouteHelpers.blog_post_path(this.blog_post.to_param())"],
        ),
        (
            roundhouse::project::BuildTarget::Rust,
            "src/route_helpers.rs",
            "src/controllers/pages_controller.rs",
            ["pub fn blog_post_path(id: &str)", "RouteHelpers::blog_post_path(&(self.blog_post.to_param()))"],
        ),
    ] {
        let (emitted, errors) = blog_post_app().emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:#?}");
        let helpers = std::fs::read_to_string(emitted.join(helper)).expect("route helpers");
        assert!(helpers.contains(signature), "{target:?}: `blog_post_path` does not take `to_param` as `{signature}`:\n{helpers}");
        let pages = std::fs::read_to_string(emitted.join(controller)).expect("pages controller");
        assert!(pages.contains(call), "{target:?}: the controller does not pass `{call}`:\n{pages}");
    }
}

const FEATURED_TEST: &str = r#"require "test_helper"

class FeaturedControllerTest < ActionDispatch::IntegrationTest
  test "a helper naming no model fills the segment as its controller does" do
    article = Article.create!(title: "Slugged", body: "A body long enough to save.")
    get "/featured/#{article.id}/jump"
    assert_redirected_to featured_url(article)
  end
end
"#;

/// A test's route helper sends a record `to_param` only where the segment table does, the table its controller reads:
/// a helper whose route names no model (`as: :featured` on `PagesController`) keeps an id-shaped segment, so the
/// controller redirects to the id, and the test, which typed the record and sent it `to_param`, expected another URL.
/// Both take the id there, as upstream did; Rails would take `to_param`, a gap of the table's lookup.
#[test]
fn a_test_fills_a_segment_its_controller_fills_with_the_id() {
    app()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/featured/:id\" => \"pages#featured\", as: :featured\n  get \"/featured/:id/jump\" => \"pages#jump\"\n",
        )
        .write(
            "app/controllers/pages_controller.rb",
            "class PagesController < ApplicationController\n  def featured\n    render plain: Article.find(params.expect(:id)).title\n  end\n\n  def jump\n    @article = Article.find(params.expect(:id))\n    redirect_to featured_url(@article)\n  end\nend\n",
        )
        .write("test/controllers/featured_controller_test.rb", FEATURED_TEST)
        .run_tests(&["test/controllers/featured_controller_test.rb"])
        .assert_passes();
}

/// A record an action's call of a helper method assigns, under an ivar that names no model (`@record`), fills a
/// `to_param` segment with its `to_param`: nothing types that ivar in the action, so once the segment table left the
/// segment to the Ruby route-param pass, which finds a record by its type or its name, the record reached
/// `article_path` whole and its `to_s` was the URL. (A `before_action` is spliced into the action, which types it.)
#[test]
fn a_helper_assigned_record_fills_the_segment_with_to_param() {
    app()
        .edit(
            "app/controllers/articles_controller.rb",
            "  def edit\n  end\n",
            "  def edit\n  end\n\n  def jump\n    load_record\n    redirect_to article_url(@record)\n  end\n",
        )
        .edit(
            "app/controllers/articles_controller.rb",
            "  private\n",
            "  private\n    def load_record\n      @record = Article.find(params.expect(:id))\n    end\n\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/jump/:id\" => \"articles#jump\"\n")
        .run_ruby(
            r##"def location(response)
  response[1].find { |k, _| k.downcase == "location" }&.last.to_s
end
article = Article.create!(title: "Slugged", body: "A body long enough to save.")
jumped = Main.run_rack(
  "REQUEST_METHOD" => "GET", "PATH_INFO" => "/jump/#{article.id}", "QUERY_STRING" => "",
  "HTTP_ACCEPT" => "text/html", "rack.input" => StringIO.new("")
)
raise "jump: #{jumped[0]} #{location(jumped)}" unless location(jumped).end_with?("/articles/#{article.id}-post")
puts "helper-assigned record passed"
"##,
        )
        .assert_passes();
}

const HELPER_RECORD_TEST: &str = r#"require "test_helper"

class HelperRecordsControllerTest < ActionDispatch::IntegrationTest
  def load_record
    @record = articles(:one)
  end

  test "an untyped record a helper method assigns fills the segment" do
    load_record
    get article_url(@record)
    assert_response :success
  end

  test "an untyped record's redirect matches the controller's" do
    load_record
    patch article_url(@record), params: { article: { title: "Renamed" } }
    assert_redirected_to "http://www.example.com/articles/#{@record.id}-post"
    assert_redirected_to article_url(@record)
  end
end
"#;

/// A record a test helper method assigns, under an ivar that names no model (`@record`), fills a `to_param` segment
/// with its `to_param`, as the controller's redirect does: nothing types that ivar in the test, the segment table kept
/// the earlier projection off it, and the untyped-record fallback ran only in controllers, so the record reached
/// `article_path` whole and its `to_s` was the URL.
#[test]
fn a_test_helper_assigned_record_fills_the_segment_with_to_param() {
    app()
        .write("test/controllers/helper_records_controller_test.rb", HELPER_RECORD_TEST)
        .run_tests(&["test/controllers/helper_records_controller_test.rb"])
        .assert_passes();
}

/// A defaulted segment ahead of a required one is a keyword of its helper (`scope defaults: { article_id: "me" }`
/// over `:id`), so the helper's first positional argument is the `:id`: an untyped record there takes its id, not the
/// `to_param` of the model the defaulted segment names.
#[test]
fn a_keyworded_default_segment_leaves_the_positional_segments_in_place() {
    let (emitted, _) = app()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  scope \"/boards/:article_id\", as: :board, defaults: { article_id: \"me\" } do\n    get \"/comments/:id\" => \"comments#peek\", as: :peek_comment\n  end\n",
        )
        .edit(
            "app/controllers/comments_controller.rb",
            "  private\n",
            "  def peek\n    load_comment\n    redirect_to board_peek_comment_url(@record)\n  end\n\n  private\n    def load_comment\n      @record = Comment.find(params.expect(:id))\n    end\n\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let src = std::fs::read_to_string(emitted.join("app/controllers/comments_controller.rb")).expect("read");
    let call = src.lines().find(|l| l.contains("board_peek_comment_path(")).unwrap_or_else(|| panic!("{src}"));
    assert!(call.contains("@record.id") && !call.contains("to_param"), "{call}");
}
