//! `alias_method` in a model body naming what no `def` of that body defines: Rails resolves an association reader, an
//! `attr_accessor` and an inherited record method, and raises NameError for a column. All four used to vanish.

use super::emit_and_run;

const BODY: &str = r#"  validates :title, presence: true
  attr_accessor :draft
  alias_method :notes, :comments
  alias_method :draft_flag, :draft
  alias_method :store!, "save!"
"#;

const SCRIPT: &str = r#"a = Article.new(title: "Title", body: "A body long enough")
a.draft = "yes"
a.store!
got = [a.draft_flag, a.notes.to_a, Article.count]
raise "got #{got.inspect}" unless got == ["yes", [], 1]
puts "aliases passed"
"#;

fn app(body: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("app/models/article.rb", "  validates :title, presence: true\n", body)
}

#[test]
fn alias_method_resolves_what_rails_defines_in_the_class_body() {
    let run = app(BODY).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("aliases passed"), "{}", run.stdout);
}

#[test]
fn alias_method_of_a_column_is_refused() {
    let run = app("  validates :title, presence: true\n  alias_method :heading, :title\n").run_ruby("puts 1");
    assert!(run.errors.iter().any(|e| e.contains("alias heading title names a column")), "{:?}", run.errors);
}
