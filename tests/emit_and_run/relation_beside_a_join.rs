//! Three relation calls: `order(:id)` beside a join names its own table
//! (`id` is a column of both), `from` takes a relation and the name it
//! goes by, which is what a column is written on (`recent` has no
//! `comments.id`), and `owner.association.where.not(…)` stays a relation.
//! The tests pass unchanged in the generated blog on Rails 8.1
//! (`bin/rails test`).

use super::emit_and_run;

const FILE: &str = "test/models/comment_lists_test.rb";

#[test]
fn relation_calls_beside_a_join_run_as_on_rails() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/comment_lists.rb",
            r##"class CommentLists
  def self.said(relation)
    relation.map { |comment| "#{comment.commenter}/#{comment.article.title}" }
  end

  def self.by_id = Comment.joins(:article).order(:id).pluck(:commenter)
  def self.joined_later = Comment.order(:body, :id).joins(:article).pluck(:commenter)
  def self.by_title = Comment.joins(:article).select("comments.*, articles.title AS about").order("about DESC, commenter").map(&:commenter)
  def self.agreed = said(Comment.from(Comment.where(body: "Agreed."), :comments).order(:id))
  def self.agreed_of(model) = said(model.from(model.where(body: "Agreed."), model.table_name).order(:id))
  def self.discussed = Article.joins(:comments).select("comments.*")
  def self.recent = Comment.from(discussed, :recent)
  def self.recent_by_id = recent.select("recent.*").order(:id).map(&:commenter)
  def self.recent_by_body = recent.select("recent.*").order(body: :desc, id: :desc).map(&:commenter)
  def self.recent_names = recent.select(:commenter, :article_id).map(&:commenter).sort
  def self.recent_per_article = recent.group(:article_id).count
  def self.recently_discussed = Article.where(id: recent.select(:article_id)).order(:title).pluck(:title)
  def self.quoted = Comment.from(Comment.where("body <> ?", "no comments here"))
  def self.others_on(article) = article.comments.where.not(commenter: "ann").order(:id).pluck(:commenter)
end
"##,
        )
        .edit("db/schema.rb", "    t.string \"commenter\"\n", "    t.string \"commenter\"\n    t.integer \"group_id\"\n")
        .edit(
            "db/schema.rb",
            "  add_foreign_key \"comments\", \"articles\"\n",
            "  create_table \"groups\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"kind\"\n  end\n\n  add_foreign_key \"comments\", \"articles\"\n",
        )
        .write("app/models/group.rb", "class Group < ApplicationRecord\n  has_many :comments\nend\n")
        .edit(
            "app/models/comment.rb",
            "  belongs_to :article\n",
            r##"  belongs_to :article

  def self.agreed_names = Comment.from(Comment.where(body: "Agreed."), :comments).order(:id).pluck(:commenter)
  def self.agreed_count = from(where(body: "Agreed.")).count
  def self.first_two
    first = order(:id).limit(2)
    from(first, :first_two).order(id: :desc).pluck(:commenter)
  end
"##,
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def said_last = Comment.from(comments, :comments).order(id: :desc).pluck(:commenter)\n  def digest = CommentDigest.from(comments).names\n  def names = Remark.from(comments).order(:commenter).pluck(:commenter)\n",
        )
        .write(
            "app/models/comment_digest.rb",
            r##"class CommentDigest
  attr_reader :names

  def self.from(comments) = new(comments.map(&:commenter))
  def initialize(names) = @names = names
end
"##,
        )
        .write(
            "app/models/comment_search.rb",
            r##"class CommentSearch
  def self.from(comments) = Remark.where(commenter: comments.map(&:commenter))
  def self.about(article) = from(article.comments).order(:commenter).pluck(:commenter)
end
"##,
        )
        .write(
            "app/models/remark.rb",
            r##"class Remark < ApplicationRecord
  self.table_name = "comments"

  def self.from(comments) = where(commenter: comments.map(&:commenter))
end
"##,
        )
        .write(
            FILE,
            r#"require "test_helper"

class CommentListsTest < ActiveSupport::TestCase
  setup do
    Comment.delete_all
    Article.delete_all
    @one = Article.create!(title: "One", body: "A body long enough.")
    @two = Article.create!(title: "Two", body: "A body long enough.")
    Comment.create!(article_id: @one.id, commenter: "ann", body: "Agreed.")
    Comment.create!(article_id: @one.id, commenter: "bob", body: "Agreed.")
    Comment.create!(article_id: @two.id, commenter: "ann", body: "Not so.")
  end

  test "a column an order names beside a join is the model's own" do
    assert_equal [ "ann", "bob", "ann" ], CommentLists.by_id
    assert_equal [ "ann", "bob", "ann" ], CommentLists.joined_later
  end

  test "a String order is read as written" do
    assert_equal [ "ann", "ann", "bob" ], CommentLists.by_title
  end

  test "from takes a relation and its name" do
    assert_equal [ "ann/One", "bob/One" ], CommentLists.agreed
    assert_equal [ "ann/One", "bob/One" ], CommentLists.agreed_of(Comment)
  end

  test "so it does in the model itself" do
    assert_equal [ "ann", "bob" ], Comment.agreed_names
    assert_equal 2, Comment.agreed_count
    assert_equal [ "bob", "ann" ], Comment.first_two
  end

  test "an association is read from as a relation" do
    assert_equal [ "bob", "ann" ], @one.said_last
  end

  test "a from of the app's own is handed the comments the article holds" do
    one = Article.includes(:comments).where(id: @one.id).to_a.first
    one.comments.each { |comment| comment.commenter = "cat" if comment.commenter == "ann" }
    assert_equal [ "bob", "cat" ], one.digest.sort
    Remark.create!(article_id: @two.id, commenter: "cat", body: "Kept.")
    assert_equal [ "bob", "cat" ], one.names
    assert_equal [ "bob", "cat" ], CommentSearch.about(one)
  end

  test "a relation under another name has that name's columns alone" do
    assert_equal [ "ann", "bob", "ann" ], CommentLists.recent_by_id
    assert_equal [ "ann", "bob", "ann" ], CommentLists.recent_by_body
    assert_equal @two.id, CommentLists.recent.maximum(:article_id)
    assert_equal [ "ann", "bob", "ann" ], CommentLists.recent.order(:id).pluck(:commenter)
    assert_equal Comment.order(:id).ids, CommentLists.recent.order(:id).ids
    assert_equal [ "bob", "Agreed." ], CommentLists.recent.where("commenter = ?", "bob").pluck(:commenter, :body).first
  end

  test "select and group on it write that name's columns" do
    assert_equal [ "ann", "ann", "bob" ], CommentLists.recent_names
    assert_equal({ @one.id => 2, @two.id => 1 }, CommentLists.recent_per_article)
    assert_equal [ "One", "Two" ], CommentLists.recently_discussed
  end

  test "a relation without a name does not take the table's from a value" do
    assert_equal "bob", CommentLists.quoted.maximum(:commenter)
    assert_equal [ "ann", "bob", "ann" ], CommentLists.quoted.order(:id).pluck(:commenter)
  end

  test "a table named as an SQL keyword is known in its source" do
    group = Group.create!(name: "Readers", kind: "open")
    Comment.update_all(group_id: group.id)
    open = Group.from("(SELECT * FROM groups WHERE kind = 'open') AS groups").joins(:comments)
    assert_equal [ [ group.id, "Readers" ] ], open.distinct.pluck(:id, :name)
    assert_equal [ group.id ], open.ids.uniq
    assert_equal [ "open" ], open.group(:kind).pluck(:kind)
  end

  test "a String source is asked for its own columns" do
    assert_equal [ "ann", "bob" ], Comment.from("(SELECT * FROM comments WHERE body = 'Agreed.') agreed").order(:id).pluck(:commenter)
  end

  test "except leaves the name of the source out with it" do
    assert_equal [ "ann", "bob", "ann" ], CommentLists.recent.except(:from).order(:id).pluck(:commenter)
  end

  test "where.not on an association stays a relation" do
    assert_equal [ "bob" ], CommentLists.others_on(@one)
  end
end
"#,
        )
        .run_test(FILE);
    run.assert_passes();
}
