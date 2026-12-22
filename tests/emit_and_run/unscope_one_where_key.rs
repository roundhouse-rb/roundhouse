//! `unscope(where: :body)` takes one key out of a `where` that was given
//! two, and out of a condition that came in with `merge`. The script runs
//! unchanged in the generated blog on Rails 8.1 (`bin/rails runner`).

use super::emit_and_run;

const SCRIPT: &str = r##"Article.destroy_all
%w[one two].each { |title| Article.create!(title: title, body: "The first body.") }
Article.create!(title: "one", body: "Another body.")
names = ->(relation) { relation.order(:id).map { |article| "#{article.title}/#{article.body}" } }

both = Article.where(title: "one", body: "The first body.")
raise names.(both).inspect unless names.(both) == ["one/The first body."]
got = names.(both.unscope(where: :body))
raise "one of two keys: #{got}" unless got == ["one/The first body.", "one/Another body."]

merged = Article.where(title: "one").merge(Article.where(body: "Another body."))
raise names.(merged).inspect unless names.(merged) == ["one/Another body."]
got = names.(merged.unscope(where: :body))
raise "a merged key: #{got}" unless got == ["one/The first body.", "one/Another body."]
got = names.(merged.unscope(where: :title))
raise "the other key: #{got}" unless got == ["one/Another body."]

nested = Comment.joins("INNER JOIN articles ON articles.id = comments.article_id").where(articles: { title: "one", body: "Another body." })
Comment.create!(article_id: Article.find_by!(body: "Another body.").id, commenter: "ann", body: "Agreed.")
Comment.create!(article_id: Article.find_by!(title: "two").id, commenter: "bob", body: "Agreed.")
got = [nested.map(&:commenter), nested.unscope(where: :title).map(&:commenter)]
raise "another table's two keys: #{got}" unless got == [["ann"], ["ann"]]
got = Comment.joins("INNER JOIN articles ON articles.id = comments.article_id").where(articles: { title: "one", body: "The first body." }).unscope(where: :title).map(&:commenter)
raise "another table's other key: #{got}" unless got == ["bob"]

first = Article.order(:id).first
got = [Article.excluding(first).count, Article.excluding(first).unscope(where: :id).count, Article.all.merge(Article.excluding(first)).unscope(where: :id).count]
raise "excluding: #{got}" unless got == [2, 3, 3]

built = Article.where(title: "new").merge(Article.where(body: "A body for it.")).first_or_initialize
raise "built: #{built.title} #{built.body}" unless [built.title, built.body] == ["new", "A body for it."]
built = Article.where(title: "new").merge(Article.where(body: "A body for it.")).unscope(where: :title).first_or_initialize
raise "built: #{built.title.inspect} #{built.body}" unless [built.title, built.body] == [nil, "A body for it."]
built = Comment.joins("INNER JOIN articles ON articles.id = comments.article_id").where(commenter: "cat").merge(Article.where(body: "A body for it.")).first_or_initialize
raise "built: #{built.commenter} #{built.body.inspect}" unless [built.commenter, built.body] == ["cat", nil]
puts "unscoped one key"
"##;

#[test]
fn unscope_takes_one_key_out_of_two_and_out_of_a_merge() {
    let run = emit_and_run::real_blog().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("unscoped one key"), "{}", run.stdout);
}

/// A range is SQL by the time the relation sees it, so a merged one cannot
/// be taken off by its column. Rails does take it off: it is refused here,
/// as before, and not left on. A condition beside it still comes off.
#[test]
fn a_merged_range_refuses_to_be_unscoped() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n  scope :recent, -> { where(created_at: 1.week.ago..) }\n",
        )
        .run_ruby(
            r##"titled = Article.where(title: "one")
begin
  titled.merge(Article.recent).unscope(where: :created_at).count
  raise "the range was left on without a word"
rescue NotImplementedError
end
raise "the title" unless Article.recent.merge(titled).unscope(where: :title).count == Article.count
puts "a range is refused"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("a range is refused"), "{}", run.stdout);
}
