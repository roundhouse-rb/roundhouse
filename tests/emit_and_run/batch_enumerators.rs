//! `in_batches` and `find_in_batches` without a block, whose enumerator walks the batches. Each expected value is
//! ActiveRecord 8.1.4.1's.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write(
        "app/models/walk.rb",
        r##"class Walk
  def self.each_with_index
    r = []
    Article.in_batches(of: 2).each_with_index { |articles, i| r << "#{i} #{articles.count}" }
    r
  end

  def self.where_with_index
    r = []
    Article.where(body: "odd").in_batches(of: 1).each_with_index do |articles, i|
      next if i == 1
      articles.update_all(title: "n#{i}")
      r << articles.first.title
    end
    r
  end

  def self.each_batch
    r = []
    Article.in_batches(of: 2).each { |articles| r << articles.map(&:title).join }
    r
  end

  def self.map_batches
    Article.in_batches(of: 2).map { |articles| articles.count }
  end

  def self.each_record
    r = []
    Article.in_batches(of: 2, order: :desc).each_record do |article|
      break if article.title == "b"
      r << article.title
    end
    r
  end

  def self.arrays_with_index
    r = []
    Article.order(title: :desc).find_in_batches(batch_size: 2).with_index { |articles, i| r << "#{i} #{articles.map(&:title).join}" }
    r
  end

  def self.bulk
    Article.in_batches(of: 2).update_all(body: "all")
    Article.where(body: "all").count
  end
end
"##,
    )
}

const SCRIPT: &str = r##"
def check(name, got, want)
  raise "#{name}: #{got.inspect}, Rails #{want.inspect}" unless got == want
end

Article.delete_all
["a", "b", "c", "d", "e"].each_with_index { |title, i| Article.insert({ title: title, body: i.even? ? "even" : "odd" }) }
check "each_with_index", Walk.each_with_index, ["0 2", "1 2", "2 1"]
check "each", Walk.each_batch, ["ab", "cd", "e"]
check "map", Walk.map_batches, [2, 2, 1]
check "each_record", Walk.each_record, ["e", "d", "c"]
check "find_in_batches with_index", Walk.arrays_with_index, ["0 ab", "1 cd", "2 e"]
check "where", Walk.where_with_index, ["n0"]
check "where, the others", Article.order(:id).map(&:title), ["a", "n0", "c", "d", "e"]
check "bulk", Walk.bulk, 5
puts "batches passed"
"##;

#[test]
fn a_blockless_batch_walk_yields_the_batches() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("batches passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_blockless_batch_walk_yields_the_batches_natively() {
    let database = "Db.configure(\":memory:\")\nSchema.statements.each { |sql| Db.exec(sql) }\nActiveRecord.adapter = SqliteAdapter\n";
    let run = app().run_spinel(&format!("{database}{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("batches passed"), "{}", run.stdout);
}
