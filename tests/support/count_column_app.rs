//! `count(column)` counts that column as Rails' SQL does (`COUNT(col)`, `COUNT(distinct col)`), on a model, a relation
//! and an association, within a LIMIT/OFFSET window as Rails' subquery counts it, and a class method's `where(…)` before a column calculation stays a relation. lobsters' `Domain#n_submitters` is `stories.count("distinct user_id")`: the association's
//! loaded Array took it as `Array#count(obj)` and answered 0. Shared by `emit_and_run::count_column` (ruby) and
//! `spinel_toolchain::count_column` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/models/count_column_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n\n  def n_commenters\n    comments.count(\"distinct commenter\")\n  end\n\n  def n_named\n    comments.count(:commenter)\n  end\n\n  def n_matching(body)\n    Comment.where(article_id: id, body: body).count(\"distinct commenter\")\n  end\n\n  def self.n_commenters_everywhere\n    Comment.count(\"distinct commenter\")\n  end\n",
        )
        .edit(
            "app/models/comment.rb",
            "  belongs_to :article\n",
            "  belongs_to :article\n\n  def self.named_twos\n    where(body: \"two\").count(:commenter)\n  end\n\n  def self.last_two_id\n    where(body: \"two\").maximum(:id)\n  end\n\n  def self.named_by(column)\n    where(body: \"two\").count(column)\n  end\n\n  def self.named_held\n    q = where(body: \"two\")\n    q.count(:commenter)\n  end\n\n  def self.counts_in_array(n)\n    [Comment.count].count(n)\n  end\n\n  def self.literal_in_array\n    [Comment.count].count(2)\n  end\n",
        )
        .write(
            TEST,
            r#"require "test_helper"

class CountColumnTest < ActiveSupport::TestCase
  test "count with a column counts it in SQL" do
    Comment.delete_all
    article = Article.create!(title: "Counts", body: "Body long enough.")
    other = Article.create!(title: "Others", body: "Body long enough.")
    article.comments.create!(commenter: "bea", body: "one")
    article.comments.create!(commenter: "bea", body: "two")
    article.comments.create!(commenter: "cal", body: "two")
    other.comments.create!(commenter: "dee", body: "two")
    assert_equal 2, article.n_commenters
    assert_equal 3, article.n_named
    assert_equal 2, article.n_matching("two")
    assert_equal 3, Article.n_commenters_everywhere
    assert_equal 3, article.comments.count
    assert_equal 4, Comment.count(:all)
    assert_equal 3, article.comments.count(:all)
    assert_equal 3, Comment.distinct.count("comments.commenter")
    assert_equal 3, Comment.distinct.count(:commenter)
    assert_equal 4, Comment.named_twos + 1
    assert_equal Comment.order(:id).last.id, Comment.last_two_id
    assert_equal 3, Comment.named_by(:commenter)
    assert_equal 3, Comment.named_held
    assert_equal 1, Comment.counts_in_array(4)
    assert_equal 0, Comment.counts_in_array(2)
    assert_equal 0, Comment.literal_in_array
    assert_equal 3, Comment.distinct.count("COALESCE(commenter, 'distinct')")
    assert_equal 0, Comment.having("COUNT(*) > 10").count(:commenter)
    assert_equal 4, Comment.having("COUNT(*) > 1").count(:commenter)
    assert_equal 0, Comment.having("COUNT(*) > 10").count
    assert_equal({ "one" => 1, "two" => 3 }, Comment.group(:body).count(:all))
    assert_equal({ "one" => 1, "two" => 3 }, Comment.group(:body).distinct.count(:commenter))
    assert_equal({ "bea" => 2, "cal" => 1, "dee" => 1 }, Comment.group(:commenter).count(:body))
    assert_equal 2, Comment.limit(2).count
    assert_equal 1, Comment.offset(3).count
    assert_equal 0, Comment.limit(0).count
    assert_equal 2, Comment.limit(2).size
    assert_equal 2, Comment.order(:id).limit(2).count(:commenter)
    assert_equal 2, Comment.distinct.limit(2).count(:commenter)
    assert_equal 1, Comment.order(:id).offset(3).count(:all)
    windowed = Comment.limit(1)
    assert_equal false, windowed.count > 1
    assert_equal true, Comment.limit(3).count > 2
    assert_equal 2, Comment.limit(2).count("*")
    assert_equal 2, Comment.from("(SELECT * FROM comments) AS recent").distinct.limit(2).count
    assert_equal 2, Comment.from("comments AS comments").joins("INNER JOIN articles ON articles.id = comments.article_id").distinct.limit(2).count
    assert_equal 2, Comment.select("MAX(id) AS max_id").limit(2).count(:all)
    assert_equal 2, Comment.joins("INNER JOIN articles ON articles.id = comments.article_id").order(:id).limit(2).count(:body)
  end
end
"#,
        )
}
