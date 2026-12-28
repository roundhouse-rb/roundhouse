//! Classes and modules written beside the model in a file of `app/models`. Ruby loads them with the model's file, and
//! the emitted program did not have them: `check` reported a read of one in a method, and nothing for one read in a
//! callback's or an option's block, nor for a subclass. The answers are ActiveRecord 8.1.4.1's.

use super::emit_and_run;

const ARTICLE: &str = r#"class Article < ApplicationRecord
  has_many :comments, dependent: :destroy
  after_create { ArticleLog.seen << title }
  validates :body, exclusion: { in: ->(_) { ArticleWords::REFUSED } }

  def tag = ArticleText.wrap(title)
  def fail_with = raise(ArticleError, "x")

  class Part
    def value = ArticleLog.seen.length
  end
end

class ArticleLog
  def self.seen = (@seen ||= [])
end

class ArticleLog
  def self.last = seen.last
end

class ArticleWords
  REFUSED = %w[spam].freeze
end

module ArticleText
  def self.wrap(text) = "<#{text}>"
end

class ArticleError < StandardError; end

class ArticleSize < Data.define(:words)
  def long? = words > 2
end
"#;

const NAMESPACED: &str = r#"module Billing
  class Note < ApplicationRecord
    self.table_name = "comments"

    def total = Total.new(commenter.length).to_i
  end

  class Total
    def initialize(value) = @value = value
    def to_i = @value * 2
  end
end
"#;

#[test]
fn what_a_file_writes_after_its_model_is_there() {
    emit_and_run::real_blog()
        .write("app/models/article.rb", ARTICLE)
        .write("app/models/billing/note.rb", NAMESPACED)
        .run_ruby(
            r##"
article = Article.create!(title: "T", body: "a body")
error = begin
  article.fail_with
rescue ArticleError => e
  e.message
end
got = [
  ArticleLog.seen,
  ArticleLog.last,
  article.tag,
  Article.new(title: "S", body: "spam").valid?,
  error,
  Article::Part.new.value,
  ArticleSize.new(words: 3).long?,
  Billing::Note.new(commenter: "abc").total,
  Billing::Total.new(4).to_i
]
want = [["T"], "T", "<T>", false, "x", 1, true, 6, 8]
raise got.inspect unless got == want
"##,
        )
        .assert_passes();
}

/// A module the model includes, a Concern among them, comes first in the file: the emitted model named a constant that
/// was not there, and the program stopped as it loaded.
#[test]
fn a_module_written_before_its_model_is_included() {
    emit_and_run::real_blog()
        .write(
            "app/models/article.rb",
            r#"module ArticleTag
  def tag = "<#{title}>"
end

module Priced
  extend ActiveSupport::Concern

  included do
    validates :title, length: { maximum: 5 }
    scope :short, -> { where("length(title) < 3") }
  end

  def price = title.length * 2
end

class Article < ApplicationRecord
  include ArticleTag
  include Priced

  has_many :comments, dependent: :destroy
end
"#,
        )
        .run_ruby(
            r##"
Article.create!(title: "ab", body: "a body")
Article.create!(title: "abcd", body: "a body")
got = [
  Article.new(title: "ab").tag,
  Article.new(title: "abc").price,
  Article.new(title: "abcdef").valid?,
  Article.where(body: "a body").short.map(&:title)
]
want = ["<ab>", 6, false, ["ab"]]
raise got.inspect unless got == want
"##,
        )
        .assert_passes();
}

/// Another model in the file stays out: without its columns it would be a class that fails far from its cause, and a
/// read of it is still reported.
#[test]
fn a_second_model_in_the_file_is_still_reported() {
    let (_tree, errors) = emit_and_run::real_blog()
        .write(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n  has_many :comments, dependent: :destroy\n  def other = Remark.new\nend\n\nclass Remark < ApplicationRecord\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("Remark")), "{errors:#?}");
}
