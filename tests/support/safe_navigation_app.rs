//! `&.` whose receiver is no plain read (#938): `a.b&.c` binds `a.b` once, tests it for nil alone, and calls through.
//!
//! The answers are Rails 8.1.4's for the same model test.

use super::emit_and_run;

/// Each method takes `&.` through one position: a chain, an interpolation, a condition, an `||`, an argument, a
/// statement, a block. `once_text` counts the rows its receiver destroys.
const METHODS: &str = r##"
  def size_text
    size = comments.first&.body&.length
    size.nil? ? "nil" : size.to_s
  end

  def shout_text
    "#{comments.first&.commenter&.upcase}!"
  end

  def flag_text
    comments.first&.body&.length ? "some" : "none"
  end

  def or_text
    comments.first&.commenter || "nobody"
  end

  def deep_text
    size = comments.first&.article&.title&.upcase&.length
    size.nil? ? "nil" : size.to_s
  end

  def counted_comment
    found = comments.first
    found.destroy unless found.nil?
    found
  end

  def once_text
    before = Comment.count
    size = counted_comment&.body&.length
    ran = before - Comment.count
    size.nil? ? "nil/#{ran}" : "#{size}/#{ran}"
  end

  def zero_or_nil
    comments.empty? ? nil : 0
  end

  def zero_text
    text = zero_or_nil&.to_s
    text.nil? ? "nil" : text
  end

  def false_or_nil
    comments.empty? ? nil : false
  end

  def false_text
    text = false_or_nil&.to_s
    text.nil? ? "nil" : text
  end

  def both_text
    left = comments.first&.commenter
    right = comments.last&.commenter
    "#{left}/#{right}"
  end

  def and_text
    if persisted? && comments.first&.commenter
      "yes"
    else
      "no"
    end
  end

  def saved_text
    comments.first&.save
    comments.last&.save ? "saved" : "none"
  end

  def label_of(name)
    name.nil? ? "nil" : name
  end

  def argument_text
    label_of(comments.first&.commenter)
  end

  def reach_report
    "#{size_text}|#{shout_text}|#{flag_text}|#{or_text}|#{deep_text}|#{zero_text}|#{false_text}|#{both_text}|#{and_text}|#{saved_text}|#{argument_text}|#{once_text}"
  end

  def early_text
    return comments.first&.commenter || "early" if comments.empty?
    name = comments.first&.commenter
    name.nil? ? "nil" : name
  end

  def unless_text
    unless comments.first&.commenter
      return "blank"
    end
    text = "present"
    text
  end

  def predicate_text
    comments.first&.persisted? ? "row" : "none"
  end

  def negated_text
    !comments.first&.persisted? ? "none" : "row"
  end

  def either_text
    if comments.empty? || comments.first&.body&.empty?
      "blank"
    else
      "text"
    end
  end

  def join_text
    comments.map { |comment| comment.article&.title&.length.to_s }.join(",")
  end

  def ivar_text
    @found = comments.first
    @found&.commenter.nil? ? "nil" : "held"
  end

  def local_text
    row = comments.last
    row&.commenter.nil? ? "nil" : "held"
  end

  def args_text
    comments.first&.commenter&.downcase&.upcase.to_s
  end

  def title_text
    title&.upcase.to_s
  end

  def words_text
    count = 0
    comments.first&.body&.split(" ")&.each { |word| count += 1 if word.length > 6 }
    count.to_s
  end

  def maybe_text(given)
    given ? "ab" : nil
  end

  def absent_text
    size = maybe_text(comments.empty?)&.length
    size.nil? ? "nil" : size.to_s
  end

  def edge_report
    "#{early_text}|#{unless_text}|#{predicate_text}|#{negated_text}|#{either_text}|#{join_text}|#{local_text}|#{args_text}|#{title_text}|#{words_text}|#{absent_text}"
  end
"##;

const SIGNATURES: &str = "class Article < ApplicationRecord
  def size_text: () -> String
  def shout_text: () -> String
  def flag_text: () -> String
  def or_text: () -> String
  def deep_text: () -> String
  def counted_comment: () -> Comment?
  def once_text: () -> String
  def zero_or_nil: () -> Integer?
  def zero_text: () -> String
  def false_or_nil: () -> bool?
  def false_text: () -> String
  def both_text: () -> String
  def and_text: () -> String
  def saved_text: () -> String
  def label_of: (String? name) -> String
  def argument_text: () -> String
  def reach_report: () -> String
  def early_text: () -> String
  def unless_text: () -> String
  def predicate_text: () -> String
  def negated_text: () -> String
  def either_text: () -> String
  def join_text: () -> String
  def ivar_text: () -> String
  def local_text: () -> String
  def args_text: () -> String
  def title_text: () -> String
  def words_text: () -> String
  def maybe_text: (bool given) -> String?
  def absent_text: () -> String
  def edge_report: () -> String
end
";

const TEST: &str = r##"require "test_helper"

class ArticleTest < ActiveSupport::TestCase
  test "safe navigation reaches a row" do
    one = articles(:one)
    assert_equal "Alice|present|row|row|text|26|held|ALICE|GETTING STARTED WITH RAILS|3|nil", one.edge_report()
    assert_equal "62|ALICE!|some|Alice|26|0|false|Alice/Alice|yes|saved|Alice|62/1", one.reach_report()
  end

  test "safe navigation stops at nil" do
    two = articles(:two)
    comments(:two).destroy
    assert_equal "early|blank|none|none|blank||nil||UNDERSTANDING MVC ARCHITECTURE|0|2", two.edge_report()
    assert_equal "nil|!|none|nobody|nil|nil|nil|/|no|none|nil|nil/0", two.reach_report()
  end
end
"##;

const WRITES: &str = r##"
  def write_first
    row = comments.first
    row&.commenter = "Zed"
    row&.body ||= "never written"
    row.nil? ? "nil" : row.commenter.to_s
  end

  def write_tail
    comments.first&.commenter = "Tail"
  end
"##;

const WRITES_TEST: &str = r##"require "test_helper"

class ArticleTest < ActiveSupport::TestCase
  test "writes with a row" do
    one = articles(:one)
    assert_equal "Zed", one.write_first()
    assert_equal "Tail", one.write_tail()
  end

  test "writes with none" do
    two = articles(:two)
    comments(:two).destroy
    assert_equal "nil", two.write_first()
    assert_nil two.write_tail()
  end
end
"##;

fn with(methods: &str) -> emit_and_run::Overlay {
    let last = "  validates :body, presence: true, length: { minimum: 10 }\n";
    emit_and_run::real_blog().edit("app/models/article.rb", last, &format!("{last}{methods}"))
}

pub fn app() -> emit_and_run::Overlay {
    with(METHODS).write("sig/app/models/article.rbs", SIGNATURES).write("test/models/article_test.rb", TEST)
}

/// `a.b&.c = v` and `a&.c ||= v`, for the targets whose records are references.
pub fn writes_app() -> emit_and_run::Overlay {
    with(WRITES)
        .write("sig/app/models/article.rbs", "class Article < ApplicationRecord\n  def write_first: () -> String\n  def write_tail: () -> String?\nend\n")
        .write("test/models/article_test.rb", WRITES_TEST)
}

/// Shapes no strict target has a form for.
pub fn unwritable_app() -> emit_and_run::Overlay {
    with("\n  def loose(given)\n    given&.length\n  end\n\n  def chosen\n    label = (comments.first&.commenter = \"x\")\n    label\n  end\n")
}

/// An element read whose target answers no nil for a missing one, and an assignment that goes through nothing.
pub fn element_app() -> emit_and_run::Overlay {
    with("\n  def sizes\n    [title.length]\n  end\n\n  def first_size\n    sizes.first&.to_s\n  end\n\n  def words\n    [\"a\", \"b\"]\n  end\n\n  def second_word\n    words[1]&.upcase\n  end\n\n  def some_words(given)\n    given ? [\"a\"] : nil\n  end\n\n  def called_word\n    some_words(true)&.[](0)\n  end\n\n  def held_word\n    list = words\n    list&.[](0)\n  end\n\n  def called_local\n    list = some_words(true)\n    list&.[](0)\n  end\n\n  def counted(key)\n    count = 0\n    key.nil? ? nil : (count += 1)\n    count\n  end\n")
        .write("sig/app/models/article.rbs", "class Article < ApplicationRecord\n  def sizes: () -> Array[Integer]\n  def first_size: () -> String?\n  def words: () -> Array[String]\n  def second_word: () -> String?\n  def some_words: (bool given) -> Array[String]?\n  def called_word: () -> String?\n  def called_local: () -> String?\n  def held_word: () -> String\n  def counted: (String? key) -> Integer\nend\n")
}
