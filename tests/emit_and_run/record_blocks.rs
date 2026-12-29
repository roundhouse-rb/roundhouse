//! The block of `new`, `build`, `create` and `create!` on a model runs over the record, however it names it. Each expected
//! value is ActiveRecord 8.1.4.1's.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/note.rb",
            r#"class Note < ApplicationRecord
  self.table_name = "articles"
  after_initialize { self.body = "init #{title}" if body.nil? }

  def self.fresh
    new(title: "a") { |r| r.title = "f" }
  end

  def shout
    self.title = title.to_s.upcase
  end
end
"#,
        )
        .write("app/models/memo.rb", "class Memo < Note\nend\n")
        .write(
            "app/models/desk.rb",
            r##"class Desk
  def self.named
    [Article.new(title: "a") { |r| r.title = "n" }.title, Article.new { it.title = "i" }.title, Article.new { _1.title = "u" }.title]
  end

  def self.created
    a = Article.create!(title: "a", body: "A long enough body") { _1.title = "first" }
    b = Article.create!(title: "b", body: "A long enough body") { _1.title = "second" }
    [a.title, b.reload.title]
  end

  def self.built
    article = Article.create!(title: "a", body: "A long enough body")
    article.comments.build(body: "b") { |c| c.commenter = "Ann" }
    article.save!
    article.reload.comments.map(&:commenter)
  end

  def self.without_a_parameter
    n = 0
    Article.new(title: "a") { n = 5 }
    n
  end

  def self.leaving
    [
      Article.new(title: "a") { |r| next if r.title == "a"; r.title = "n" }.title,
      Article.new(title: "b") { |r| next if r.title == "a"; r.title = "n" }.title,
    ]
  end

  def self.passed
    name = ->(r) { r.title = "passed" }
    [Note.new(title: "a", &:shout).title, Note.new(title: "a", &name).title]
  end

  def self.wrap(&block)
    Article.new(title: "a", &block).title
  end

  def self.handed_on
    [wrap { |r| r.title = "w" }, wrap]
  end

  def self.seen_while_building
    article = Article.create!(title: "a", body: "A long enough body")
    seen = -1
    article.comments.build(body: "b") { seen = article.comments.size }
    [seen, article.comments.size]
  end

  def self.apart
    Article.new { scratch = "first" }
    Article.new { |r| scratch ||= "second"; r.title = scratch }.title
  end

  def self.shadowed
    r = 5
    title = Article.new(title: "a") { |r| r.title = "n" }.title
    "#{r} #{title}"
  end

  def self.nested
    Article.new(title: "a") { |r| r.title = Article.new(title: "i") { |r| r.title += "j" }.title + r.title }.title
  end

  def self.before_callbacks
    [Note.new(title: "a") { |r| r.title = "n" }.body, Note.new { |r| r.title = "n" }.body, Memo.new { |r| r.title = "m" }.body, Note.fresh.body]
  end

  def self.on_a_relation
    note = Note.where(title: "a").new { |r| r.title = "n" }
    [note.title, note.body.nil?]
  end

  def self.under_a_model
    memo = Memo.new(title: "a") { |r| r.title = "n" }
    "#{memo.class.name} #{memo.title}"
  end
end
"##,
        )
}

const SCRIPT: &str = r##"
def check(name, got, want)
  raise "#{name}: #{got.inspect}, Rails #{want.inspect}" unless got == want
end

check "named", Desk.named, ["n", "i", "u"]
check "created", Desk.created, ["first", "second"]
check "built", Desk.built, ["Ann"]
check "without a parameter", Desk.without_a_parameter, 5
check "leaving", Desk.leaving, ["a", "n"]
check "passed", Desk.passed, ["A", "passed"]
check "handed on", Desk.handed_on, ["w", "a"]
check "seen while building", Desk.seen_while_building, [0, 1]
check "apart", Desk.apart, "second"
check "shadowed", Desk.shadowed, "5 n"
check "nested", Desk.nested, "ija"
check "before callbacks", Desk.before_callbacks, ["init n", "init n", "init m", "init f"]
check "on a relation", Desk.on_a_relation, ["n", false]
check "under a model", Desk.under_a_model, "Memo n"
puts "record blocks passed"
"##;

#[test]
fn the_block_of_a_record_runs_before_it_is_saved_or_returned() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("record blocks passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn the_block_of_a_record_runs_before_it_is_saved_or_returned_natively() {
    let database = "Db.configure(\":memory:\")\nSchema.statements.each { |sql| Db.exec(sql) }\nActiveRecord.adapter = SqliteAdapter\n";
    let run = app().run_spinel(&format!("{database}{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("record blocks passed"), "{}", run.stdout);
}
