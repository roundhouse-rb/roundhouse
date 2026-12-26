//! `@article.delete!` as a statement calls the model's own method. The Ruby family writes the bang statements of
//! sixteen String methods as `x = x.strip`, because Spinel freezes String literals, and it did so whatever `x`
//! held: lobsters closes an account with `@user.delete!`, which keeps the row and dates it, and the page ran
//! `@user = @user.delete`. A String keeps the rewrite: Rails' record holds a copy of the one it is given, this one shares it.

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::emit_and_run;

const OWN: &str = r#"  def delete!
    update!(body: "[this article was withdrawn]")
  end

  def strip
    Article.new(title: title.strip)
  end

  def strip!
    self.title = strip.title
  end
"#;

const WITHDRAWAL: &str = r##"class Withdrawal
  def initialize(article)
    @article = article
  end

  def run
    @article.delete!
    "#{Article.count} #{@article.reload.body}"
  end

  def self.trimmed
    article = Article.new(title: " Kept ")
    held = article
    article.strip!
    "#{held.title}."
  end

  def self.turned
    first = ["a", "b"]
    second = first
    first.reverse!
    second.join
  end

  def self.kept(title)
    article = Article.create!(title: title, body: "A body long enough to save.")
    title.downcase!
    "#{article.title}, #{title}"
  end

  def self.shown
    path = "/active/page/2"
    path.sub!(%r{/page/\d+$}, "")
    path
  end
end
"##;

const ANSWERS: &str = r##"article = Article.create!(title: "Kept", body: "A body long enough to save.")
puts Withdrawal.new(article).run, Withdrawal.trimmed, Withdrawal.turned, Withdrawal.kept("Hello World".dup), Withdrawal.shown
"##;

/// What Rails answers (`rails_answers_the_statements_so`).
const EXPECTED: &str = "1 [this article was withdrawn]\nKept.\nba\nHello World, hello world\n/active\n";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/article.rb", "  validates :title, presence: true\n", &format!("  validates :title, presence: true\n\n{OWN}"))
        .write("app/models/withdrawal.rb", WITHDRAWAL)
}

#[test]
fn a_bang_statement_on_a_record_calls_its_method() {
    let run = app().run_ruby(ANSWERS);
    run.assert_passes();
    assert_eq!(run.stdout, EXPECTED);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_bang_statement_on_a_record_calls_its_method_on_spinel() {
    let run = app().run_spinel_with_db(ANSWERS);
    run.assert_passes();
    assert!(run.stdout.contains(EXPECTED), "{}", run.stdout);
}

#[test]
fn rails_answers_the_statements_so() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r##"require {helper:?}
unless RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  warn "skipping the bang statements' oracle: #{{RailsOracle.label}} needs activerecord and sqlite3"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.logger = nil
ActiveRecord::Migration.verbose = false
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.define {{ create_table(:articles) {{ |t| t.string :title; t.text :body }} }}
class Article < ActiveRecord::Base
{OWN}end
{WITHDRAWAL}{ANSWERS}"##
    );
    let Some(output) = prerequisite::output_of(std::process::Command::new("ruby").args(["-e", &script])) else {
        return;
    };
    if output.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), EXPECTED);
}
