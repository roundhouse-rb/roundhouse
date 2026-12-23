//! Rails' grouped calculations answer a Hash: `group(:x).sum(:n)`, `.count(:col)` and `.size`, where one scalar
//! for the whole relation is what the ungrouped call answers. A group the call chain does not show is answered by
//! CRuby's overlay, and raises on Spinel, whose `sum` keeps one return type.

use super::emit_and_run;

const TALLY: &str = r##"class Tally
  def self.ids_by_commenter(article)
    article.comments.group(:commenter).sum(:id)
  end

  def self.over_one
    Comment.where("id > ?", 0).group(:commenter).having("COUNT(*) > 1").sum(:article_id)
  end

  def self.articles_by_commenter
    Comment.group(:commenter).distinct.count(:article_id)
  end

  def self.halves
    Comment.group("comments.commenter").sum("comments.id * 0.5")
  end

  def self.ranked
    Comment.group(:commenter).order("sum_id DESC").limit(1).sum(:id).keys
  end

  def self.sizes
    Comment.group(:commenter).size.sort.to_h
  end

  def self.by_pair
    out = []
    Comment.joins(:article).group(:commenter, "articles.title").sum(:article_id).each { |(who, title), n| out << "#{who}/#{title}/#{n}" }
    out.sort
  end

  def self.first_size
    Comment.group(:commenter).order(commenter: :desc).limit(1).size
  end

  def self.busiest
    Comment.group(:commenter).order("count_all DESC").limit(1).size.keys
  end

  def self.buckets
    Buckets.new.group(:a).sum(:b)
  end

  def self.held(scope)
    scope.group(:commenter)
  end
end
"##;

const BUCKETS: &str = r##"class Buckets
  def group(name)
    @name = name
    self
  end

  def sum(name)
    "#{@name}+#{name}"
  end
end
"##;

const TEST: &str = r##"require "test_helper"

class TallyTest < ActiveSupport::TestCase
  test "grouped aggregates answer a Hash" do
    Comment.delete_all
    one = Article.create!(title: "First one", body: "long enough body")
    two = Article.create!(title: "Second one", body: "long enough body")
    a = one.comments.create!(commenter: "ann", body: "x")
    b = one.comments.create!(commenter: "bob", body: "x")
    c = one.comments.create!(commenter: "ann", body: "x")
    d = two.comments.create!(commenter: "ann", body: "x")

    assert_equal({ "ann" => a.id + c.id, "bob" => b.id }, Tally.ids_by_commenter(one))
    assert_equal({ "ann" => one.id * 2 + two.id }, Tally.over_one)
    assert_equal({ "ann" => 2, "bob" => 1 }, Tally.articles_by_commenter)
    assert_equal((a.id + c.id + d.id) * 0.5, Tally.halves["ann"])
    assert_equal ["ann"], Tally.ranked
    assert_equal({ "ann" => 3, "bob" => 1 }, Tally.sizes)
    assert_equal({ "bob" => 1 }, Tally.first_size)
    assert_equal ["ann"], Tally.busiest
    assert_equal "a+b", Tally.buckets
    assert_equal ["ann/First one/#{one.id * 2}", "ann/Second one/#{two.id}", "bob/First one/#{one.id}"], Tally.by_pair
  end

  test "a grouped relation the chain does not show still answers a Hash" do
    Comment.delete_all
    one = Article.create!(title: "First one", body: "long enough body")
    a = one.comments.create!(commenter: "ann", body: "x")
    assert_equal({ "ann" => a.id }, Tally.held(Comment.all).sum(:id))
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/tally.rb", TALLY).write("app/models/buckets.rb", BUCKETS).write("test/models/tally_test.rb", TEST)
}

#[test]
fn grouped_aggregates_answer_a_hash() {
    let errors = app().check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
    app().run_test("test/models/tally_test.rb").assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn grouped_aggregates_run_on_spinel() {
    let run = app().run_spinel_with_db(
        r##"article = Article.new
article.title = "First one"
article.body = "long enough body"
article.save
["ann", "bob", "ann"].each do |who|
  c = Comment.new
  c.article_id = article.id
  c.commenter = who
  c.body = "x"
  c.save
end
raise Tally.sizes.inspect unless Tally.sizes["ann"] == 2
raise Tally.over_one.inspect unless Tally.over_one == { "ann" => article.id * 2 }
raise Tally.articles_by_commenter.inspect unless Tally.articles_by_commenter["ann"] == 1
raise Tally.halves.inspect unless Tally.halves["ann"] == 2.0
raise Tally.ranked.inspect unless Tally.ranked == ["ann"]
begin
  Tally.held(Comment.all).sum(:id)
  raise "one sum for every group"
rescue NotImplementedError
  puts "grouped passed"
end
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("grouped passed"), "{}", run.stdout);
}
