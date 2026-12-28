//! A helper's block `select` over a relation and over an object with a `select` or a `filter` of its own (#2468). The answers are Rails 8.1.4's.

use super::emit_and_run;

const REVIEW: &str = "class FirstMatch
  def initialize(records)
    @records = records
  end

  def select
    [@records.find { |x| yield x }]
  end
end

class Shortlist
  def initialize(records)
    @records = records
  end

  def select(&block) = @records.select(&block)
  def filter = []
end

class Review
  def self.call(pool) = pool.select { |p| p.title.length > 4 }.size

  def self.all_of
    loaded = Article.all.to_a
    [call(Article.all), call(FirstMatch.new(loaded)), call(Shortlist.new(loaded)), call(loaded), call(Article.where(title: \"second\"))]
  end
end
";

const SCRIPT: &str = r##"
["one", "second", "third"].each { |t| Article.create!(title: t, body: "long enough body") }
got = Review.all_of
raise got.inspect unless got == [2, 1, 2, 2, 1]
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/review.rb", REVIEW)
}

#[test]
fn an_objects_own_select_is_called_beside_a_relations() {
    app().run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_objects_own_select_is_called_beside_a_relations_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
