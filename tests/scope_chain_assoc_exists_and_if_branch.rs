//! Association-relation lowering in `lower::scope_chain`:
//! 1. `mentions_assoc_lookup` must admit `exists?`, `pluck`, and `ids` (none of
//!    which `Array` implements) so a model method whose only query is
//!    `comments.exists?` or `comments.pluck(:commenter)` seeds its relation
//!    instead of calling `Array#exists?`.
//! 2. In `if cond then owner.items else Item.where(...) end`, when one branch
//!    returns a Relation of `Item` and the other is a seedable `has_many` read
//!    of `Item`, seed the `has_many` branch so downstream `.where` / `.order`
//!    works in both branches.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const ARTICLE_PATCH: &str = r#"class Article < ApplicationRecord
  def has_any_comments?
    persisted? && comments.exists?
  end

  def commenter_names
    comments.pluck(:commenter)
  end

  def comment_id_list
    comments.ids
  end
"#;

const BATCH_LIB: &str = r#"class CommentBatch
  attr_reader :article

  def initialize(article)
    @article = article
  end

  def matching(names)
    source = article ? article.comments : Comment.where.not(commenter: nil)
    source.where(commenter: names).order(:id).to_a
  end
end
"#;

#[test]
fn scope_chain_seeds_assoc_exists_pluck_ids_and_conditional_relation_branch() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            ARTICLE_PATCH,
        )
        .write("app/lib/comment_batch.rb", BATCH_LIB)
        .run_ruby(
            r#"
a1 = Article.create!(title: "First", body: "long enough body one")
a2 = Article.create!(title: "Second", body: "long enough body two")

raise "expected a1.has_any_comments? false" if a1.has_any_comments?
c1 = Comment.create!(article_id: a1.id, commenter: "ana", body: "hi")
c2 = Comment.create!(article_id: a2.id, commenter: "bia", body: "yo")

raise "expected a1.has_any_comments? true" unless a1.has_any_comments?
raise "expected pluck ['ana'], got #{a1.commenter_names.inspect}" unless a1.commenter_names == ["ana"]
raise "expected ids [c1.id], got #{a1.comment_id_list.inspect}" unless a1.comment_id_list == [c1.id]

only_a1 = CommentBatch.new(a1).matching(["ana", "bia"])
raise "expected only a1 comment, got #{only_a1.map(&:id).inspect}" unless only_a1.map(&:id) == [c1.id]

all_comments = CommentBatch.new(nil).matching(["ana", "bia"])
raise "expected both comments, got #{all_comments.map(&:id).inspect}" unless all_comments.map(&:id) == [c1.id, c2.id]

puts "scope_chain assoc exists and if branch ok"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "scope_chain assoc exists and if branch ok\n");
}
