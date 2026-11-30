//! The app `command_argument_parens`'s Ruby lane (emit_and_run) and Spinel lane (spinel_toolchain) both run.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "class Article < ApplicationRecord\n",
        r#"class Article < ApplicationRecord
  def self.guarded_build
    Article.new(title: (raise "boom"))
  rescue RuntimeError => e
    e.message
  end

  def self.guarded_list
    [1, (raise "list")]
  rescue RuntimeError => e
    e.message
  end
"#,
    )
}

pub const SCRIPT: &str = r#"got = [Article.guarded_build, Article.guarded_list]
raise "got #{got.inspect}" unless got == ["boom", "list"]
puts "parens kept"
"#;
