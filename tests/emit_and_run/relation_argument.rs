//! maybe's `EntrySearch.apply_search_filter(scope, search)` and `Transaction::Search`'s `apply_*_filter(query, …)`:
//! a method that calls a query method on a parameter takes the relation Rails' CollectionProxy is, so a has_many
//! read handed to it, directly or from a local, is the association's relation rather than the loaded Array (which
//! answers no `where`). `comments.all` is that relation too.

use super::emit_and_run;

const SEARCH: &str = "class CommentSearch\n  class << self\n    def apply_filter(scope, q)\n      return scope if q.blank?\n\n      query = scope\n      query = query.where(commenter: q)\n      query\n    end\n  end\nend\n";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/comment_search.rb", SEARCH)
        .edit("app/models/comment.rb", "class Comment < ApplicationRecord\n", "class Comment < ApplicationRecord\n  scope :by_commenter, -> { order(:commenter) }\n")
        .edit(
        "app/models/article.rb",
        "class Article < ApplicationRecord\n",
        "class Article < ApplicationRecord\n  def first_matching(q)\n    CommentSearch.apply_filter(comments, q).order(:id).first&.commenter\n  end\n\n  def through_local(q)\n    found = comments\n    found = CommentSearch.apply_filter(found, q)\n    found.order(:id).map(&:commenter).join(\",\")\n  end\n\n  def every_comment = comments.all.to_a.size\n\n  def recent_commenters = comments.all.by_commenter.map(&:commenter).join(\",\")\n\n",
    )
}

const ASSERTIONS: &str = r##"
a = Article.create!(title: "Hello", body: "A body long enough for validation.")
b = Article.create!(title: "Other", body: "A body long enough for validation.")
Comment.create!(article: a, commenter: "Ann", body: "x")
Comment.create!(article: a, commenter: "Bob", body: "y")
Comment.create!(article: b, commenter: "Bob", body: "z")
a = Article.find(a.id)
raise a.first_matching("Bob").inspect unless a.first_matching("Bob") == "Bob"
raise a.first_matching("").inspect unless a.first_matching("") == "Ann"
raise a.through_local("Bob").inspect unless a.through_local("Bob") == "Bob"
raise a.through_local(nil).inspect unless a.through_local(nil) == "Ann,Bob"
raise a.every_comment.inspect unless a.every_comment == 2
raise a.recent_commenters.inspect unless a.recent_commenters == "Ann,Bob"
puts "relation argument passed"
"##;

#[test]
fn a_has_many_read_handed_to_a_relation_parameter_is_its_relation() {
    let run = app().run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("relation argument passed"), "{}", run.stdout);
}

/// Records the pass cannot seed handed to the same parameter (`to_a`, inline or through a local, a local a multiple
/// assignment rebinds, a parked read whose owner was rebound) are refused, not emitted to raise.
#[test]
fn loaded_records_handed_to_a_relation_parameter_are_refused() {
    let errors = emit_and_run::real_blog()
        .write("app/models/comment_search.rb", SEARCH)
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def loaded_matching(q)\n    loaded = comments.to_a\n    CommentSearch.apply_filter(loaded, q)\n  end\n\n  def inline_matching(q) = CommentSearch.apply_filter(comments.to_a, q)\n\n  def rebound_matching(q)\n    found = comments\n    found, _rest = [comments.to_a, nil]\n    CommentSearch.apply_filter(found, q)\n  end\n\n  def after_rebinding(other, q)\n    owner = self\n    found = owner.comments\n    owner = other\n    CommentSearch.apply_filter(found, q)\n  end\n\n",
        )
        .check_errors();
    assert_eq!(errors.iter().filter(|e| e.contains("records passed as a relation")).count(), 4, "{errors:#?}");
}

/// Another model's `comments` defining its own `all` extension does not make `Article#comments` one: the owner's
/// association is the one read, so the argument is still the association's relation.
#[test]
fn another_owners_all_extension_leaves_this_association_seeded() {
    let run = app()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\", force: :cascade do |t|\n",
            "  create_table \"photos\", force: :cascade do |t|\n    t.string \"name\"\n  end\n\n  create_table \"articles\", force: :cascade do |t|\n",
        )
        .write("app/models/photo.rb", "class Photo < ApplicationRecord\n  has_many :comments, foreign_key: :article_id do\n    def all\n      []\n    end\n  end\nend\n")
        .run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("relation argument passed"), "{}", run.stdout);
}

/// A concern's controller helper (`scoped(scope)`), spliced into the controller, takes the relation each call hands
/// it: `scoped(@article.comments)` answers the association's own relation rather than a union over every call, so
/// the chain reaches that model's scope.
fn scoped_app() -> emit_and_run::Overlay {
    app()
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", "class Article < ApplicationRecord\n  scope :newest_first, -> { order(created_at: :desc) }\n")
        .write(
            "app/controllers/concerns/scoped.rb",
            "module Scoped\n  extend ActiveSupport::Concern\n\n  private\n\n  def scoped(scope, column: :id)\n    return scope unless params[:only]\n\n    scope.where(column => params[:only])\n  end\nend\n",
        )
        .edit("app/controllers/articles_controller.rb", "class ArticlesController < ApplicationController\n", "class ArticlesController < ApplicationController\n  include Scoped\n")
        .edit("app/controllers/articles_controller.rb", "    @articles = Article.includes(:comments).order(created_at: :desc)", "    @articles = Article.includes(:comments).newest_first")
        .edit("app/controllers/articles_controller.rb", "  def show\n  end", "  def show\n    @commenters = scoped(@article.comments).by_commenter.map(&:commenter)\n    @first = scoped(@article.comments, column: :article_id).by_commenter.first\n    @oldest = scoped(Article.first.comments).by_commenter.first\n    @mine = scoped(current_article.comments).by_commenter.to_a\n  end")
        .edit("app/views/articles/show.html.erb", "<h2", "<p id=\"scoped\"><%= @commenters.join(\",\") %>|<%= @first&.commenter %>|<%= @mine.map(&:commenter).join(\",\") %>|<%= @oldest&.commenter %></p>\n<h2")
        .edit(
            "test/controllers/articles_controller_test.rb",
            "    assert_select \"h2\", \"Comments\"\n",
            "    assert_select \"h2\", \"Comments\"\n    names = @article.comments.order(:commenter).map(&:commenter)\n    assert_select \"#scoped\", \"#{names.join(\",\")}|#{names.first}|#{names.join(\",\")}|#{Article.first.comments.order(:commenter).first&.commenter}\"\n",
        )
        .edit("app/controllers/application_controller.rb", "  stale_when_importmap_changes\n", "  stale_when_importmap_changes\n\n  private\n\n  def current_article\n    @current_article ||= Article.find(params.expect(:id)) if params[:id]\n  end\n")
}

#[test]
fn a_controller_helper_answers_the_relation_each_call_hands_it() {
    let errors = scoped_app().check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
    let run = scoped_app().run_test("test/controllers/articles_controller_test.rb");
    run.assert_passes();
}

/// A model's own query handed to the same helper (`scoped(Article.all)`) is loaded into records in argument
/// position, so the helper's `where` would meet an Array: reported, not emitted to raise.
#[test]
fn a_models_query_handed_to_a_relation_parameter_is_reported() {
    let errors = scoped_app()
        .edit("app/controllers/articles_controller.rb", "    @articles = Article.includes(:comments).newest_first", "    @articles = scoped(Article.all).newest_first")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("records passed as a relation")), "{errors:#?}");
}


/// The parent controller's memoized helper is typed when the controller is retyped for its library class, so its
/// association is seeded even when another model declares an association of the same name.
#[test]
fn a_parent_helpers_association_is_seeded_beside_a_same_named_one() {
    let overlay = || {
        scoped_app()
            .edit("db/schema.rb", "  create_table \"articles\", force: :cascade do |t|\n", "  create_table \"photos\", force: :cascade do |t|\n    t.string \"name\"\n  end\n\n  create_table \"articles\", force: :cascade do |t|\n")
            .write("app/models/photo.rb", "class Photo < ApplicationRecord\n  has_many :comments, class_name: \"Article\", foreign_key: :id\nend\n")
    };
    let (_, errors) = overlay().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    overlay().run_test("test/controllers/articles_controller_test.rb").assert_passes();
}

/// An association read loaded into records first (`comments.select { … }`) is records, not the relation.
#[test]
fn an_association_read_loaded_first_is_reported() {
    let errors = scoped_app()
        .edit("app/controllers/articles_controller.rb", "    @articles = Article.includes(:comments).newest_first", "    @articles = Article.includes(:comments).newest_first\n    @picked = scoped(Article.first.comments.select { |c| c.body.present? })")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("records passed as a relation")), "{errors:#?}");
}

/// So are records a relation chain on the association was loaded into.
#[test]
fn an_association_chain_loaded_first_is_reported() {
    let errors = scoped_app()
        .edit("app/controllers/articles_controller.rb", "    @articles = Article.includes(:comments).newest_first", "    @articles = Article.includes(:comments).newest_first\n    @picked = scoped(Article.first.comments.where(commenter: \"a\").select { |c| c.body.present? })")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("records passed as a relation")), "{errors:#?}");
}

/// An association's own scope, and `all`, hand over the relation they answer.
#[test]
fn an_association_scope_handed_to_a_helper_runs() {
    let overlay = || {
        scoped_app()
            .edit("app/controllers/articles_controller.rb", "scoped(@article.comments).by_commenter.map", "scoped(@article.comments.by_commenter).map")
            .edit("app/controllers/articles_controller.rb", "scoped(Article.first.comments)", "scoped(Article.first.comments.all)")
    };
    let (_, errors) = overlay().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    overlay().run_test("test/controllers/articles_controller_test.rb").assert_passes();
}
