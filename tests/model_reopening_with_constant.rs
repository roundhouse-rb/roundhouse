//! Reopening an ActiveRecord model in a subdirectory file to define a constant
//! (e.g. `app/models/article/summary.rb` writing `class Article; Summary = Data.define(...)`)
//! must not overwrite `app/models/article.rb` with a bare parentless reopening.
//! Both the ActiveRecord model (inheritance, constants, associations, methods,
//! concerns) and the reopened constant/Data class must survive together.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const ARTICLE_EXTRA: &str = r#"  has_many :comments, dependent: :destroy
  MAX_TITLE = 80
  include Labelable

  def summarize
    Summary.from_article(self)
  end
"#;

const ARTICLE_SUMMARY: &str = r##"class Article
  Summary = Data.define(:headline, :limit) do
    def self.from_article(article)
      new(headline: article.title, limit: Article::MAX_TITLE)
    end

    def badge
      "#{headline} (<= #{limit})"
    end
  end
end
"##;

const ARTICLE_LABELABLE: &str = r#"class Article
  module Labelable
    extend ActiveSupport::Concern

    LABELS = %w[news guide].freeze

    def primary_label
      LABELS.first
    end
  end
end
"#;

const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

check("model inherits ApplicationRecord", Article < ApplicationRecord, true)
check("model constant preserved", Article::MAX_TITLE, 80)
check("concern constant preserved", Article::Labelable::LABELS, ["news", "guide"])
a = Article.create!(title: "Hello", body: "A body long enough to validate.")
check("model record persisted", Article.find(a.id).title, "Hello")
check("concern method works", a.primary_label, "news")
check("reopened Data.define constant works", a.summarize.badge, "Hello (<= 80)")
puts "model_reopening_with_constant passed"
"##;

#[test]
fn ar_model_reopened_with_data_constant_and_nested_concern_survives_on_ruby() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            ARTICLE_EXTRA,
        )
        .write("app/models/article/summary.rb", ARTICLE_SUMMARY)
        .write("app/models/article/labelable.rb", ARTICLE_LABELABLE)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("model_reopening_with_constant passed"), "{}", run.stdout);
}
