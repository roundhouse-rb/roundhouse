//! `include Labelled` in a model (#1908): the module's instance methods answer on the model, in Ruby's lookup order.
//!
//! The answers are Rails 8.1.4's for the same model test.

use super::emit_and_run;

/// Its constants, a method of its own a method calls, and a private one.
const LABELLED: &str = r##"module Labelled
  MARK = "x"
  STAMP = "#{MARK}!"
  KINDS = %w[plain ranked].freeze

  def label
    "#{MARK}-#{title.to_s}"
  end

  def shout(mark)
    label.upcase + mark
  end

  def badge
    "labelled"
  end

  def titled?
    !title.to_s.empty?
  end

  def rename(to)
    self.title = to.to_s
    label
  end

  def nickname
    body.to_s.length > 1000 ? "long" : nil
  end

  def kind_word
    "module"
  end

  def framed(text)
    "[#{text}]"
  end

  def stamp
    STAMP
  end

  def known?(kind)
    KINDS.include?(kind)
  end

  def summary
    "s:#{hidden_word}"
  end

  private

  def hidden_word
    "hidden"
  end
end
"##;

const COUNTED: &str = r##"module Counted
  def count_word
    "count #{comments.length}"
  end

  def badge
    "counted"
  end

  def framed(text)
    "(#{text})"
  end
end
"##;

/// A Concern with a block and class methods, a module inside it, and a `super` that reaches that module.
const RANKED: &str = r##"module Ranked
  extend ActiveSupport::Concern
  include Counted

  included do
    validates :title, length: { maximum: 60 }
  end

  class_methods do
    def rank_word
      "rank"
    end
  end

  def badge
    "ranked"
  end

  def rank_text
    "#{self.class.rank_word}:#{count_word}"
  end

  def framed(text)
    "<" + super + ">"
  end
end
"##;

const TAGGED: &str = r##"module Tagged
  def tag_text
    "#{commenter.to_s}!#{body.to_s.empty? ? "e" : "b"}"
  end
end
"##;

/// Two concerns of a third go to its includer, ahead of where it has one of them already: `both` is `OrderA`'s.
const ORDERED: &str = r##"module OrderA
  extend ActiveSupport::Concern

  def both
    "a"
  end
end

module OrderB
  extend ActiveSupport::Concern

  def both
    "b"
  end
end

module OrderAb
  extend ActiveSupport::Concern

  include OrderA
  include OrderB
end
"##;

const SORTED: &str = r##"module FirstSort
  def sort_word
    "first"
  end
end

module SecondSort
  def sort_word
    "second+" + super
  end
end
"##;

/// The alias takes `FirstSort`'s, the only one there yet, and `SecondSort`'s `super` is not the model's own method of
/// the name a copy would first be given.
const COMMENT: &str = r##"  include Tagged
  include OrderB
  include OrderAb
  include FirstSort
  alias_method :first_word, :sort_word
  include SecondSort

  def sort_word_in_first_sort
    "own"
  end

  def order_report
    "#{both}|#{first_word}|#{sort_word}|#{sort_word_in_first_sort}"
  end

"##;

/// `badge` comes from the module included last, `kind_word` from the model, `module_kind` from where its alias stands,
/// and `framed` calls through both modules.
const ARTICLE: &str = r##"  include Labelled
  include Ranked

  alias_method :module_kind, :kind_word

  def kind_word
    "model"
  end

  def framed(text)
    super("{#{text}}") + "."
  end

  def module_report
    "#{label}|#{shout("!!")}|#{shout("?")}|#{badge}|#{titled? ? "t" : "f"}|#{kind_word}|#{framed("f")}|#{stamp}|#{summary}|#{count_word}|#{known?("ranked") ? "t" : "f"}|#{known?("x") ? "t" : "f"}|#{rank_text}|#{module_kind}"
  end

  def nickname_text
    nickname.nil? ? "nil" : "some"
  end

"##;

const SIGNATURES: &str = "module Labelled
  def label: () -> String
  def shout: (String mark) -> String
  def badge: () -> String
  def titled?: () -> bool
  def rename: (String to) -> String
  def nickname: () -> String?
  def kind_word: () -> String
  def framed: (String text) -> String
  def stamp: () -> String
  def known?: (String kind) -> bool
  def summary: () -> String
  def hidden_word: () -> String
end
module Counted
  def count_word: () -> String
  def badge: () -> String
  def framed: (String text) -> String
end
module Ranked
  def badge: () -> String
  def rank_text: () -> String
  def framed: (String text) -> String
  def self.rank_word: () -> String
end
module Tagged
  def tag_text: () -> String
end
module OrderA
  def both: () -> String
end
module OrderB
  def both: () -> String
end
module FirstSort
  def sort_word: () -> String
end
module SecondSort
  def sort_word: () -> String
end
class Article < ApplicationRecord
  def kind_word: () -> String
  def framed: (String text) -> String
  def module_report: () -> String
  def nickname_text: () -> String
end
";

const TEST: &str = r##"require "test_helper"

class ArticleTest < ActiveSupport::TestCase
  test "module methods answer on the model" do
    article = articles(:one)
    assert_equal "x-Getting Started with Rails|X-GETTING STARTED WITH RAILS!!|X-GETTING STARTED WITH RAILS?|ranked|t|model|<({f})>.|x!|s:hidden|count 1|t|f|rank:count 1|module", article.module_report()
    assert_equal "nil", article.nickname_text()
  end

  test "module methods write the model" do
    article = articles(:one)
    assert_equal "x-A B", article.rename("A B")
    assert article.save
    assert_equal "A B", article.title
    assert_equal "x-A B", article.label
    article.rename("ttttttttttttttttttttttttttttttttttttttttttttttttttttttttttttt")
    assert_not article.valid?
  end

  test "another model takes its own module" do
    comment = comments(:one)
    assert_equal "Alice!b", comment.tag_text
    assert_equal "a|first|second+first|own", comment.order_report
  end
end
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/concerns/labelled.rb", LABELLED)
        .write("app/models/concerns/counted.rb", COUNTED)
        .write("app/models/concerns/ranked.rb", RANKED)
        .write("app/models/concerns/tagged.rb", TAGGED)
        .write("lib/ordered.rb", ORDERED)
        .write("lib/sorted.rb", SORTED)
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", &format!("class Article < ApplicationRecord\n{ARTICLE}"))
        .edit("app/models/comment.rb", "class Comment < ApplicationRecord\n", &format!("class Comment < ApplicationRecord\n{COMMENT}"))
        .write("sig/app/models/modules.rbs", SIGNATURES)
        .write("test/models/article_test.rb", TEST)
}

/// [`app`] whose test reads no value of a method that writes its record.
pub fn elixir_app() -> emit_and_run::Overlay {
    app().write("test/models/article_test.rb", &TEST.replace("assert_equal \"x-A B\", article.rename(\"A B\")", "article.rename(\"A B\")"))
}

const INHERITED: &str = r##"require "test_helper"

class ArticleTest < ActiveSupport::TestCase
  test "a module's super reaches the inherited method" do
    article = articles(:one)
    article.rename("keep")
    assert_not article.destroy
    assert_equal 2, Article.count
    article.rename("drop")
    assert article.destroy
    assert_equal 1, Article.count
  end
end
"##;

/// A module's `destroy` that calls Active Record's, for a target whose own `super` reaches it.
pub fn inherited_super_app() -> emit_and_run::Overlay {
    let module = "module Labelled\n  def destroy\n    return false if title.to_s == \"keep\"\n    super()\n    true\n  end\n\n  def rename(to)\n    self.title = to.to_s\n  end\nend\n";
    labelled_by(module, "")
        .write("sig/app/models/modules.rbs", "module Labelled\n  def destroy: () -> bool\n  def rename: (String to) -> void\nend\n")
        .write("test/models/article_test.rb", INHERITED)
}

/// [`app`] without the alias of a module's method, which the Ruby targets report.
pub fn ruby_app() -> emit_and_run::Overlay {
    app().edit("app/models/article.rb", "  alias_method :module_kind, :kind_word\n", "  def module_kind\n    \"module\"\n  end\n")
        .edit("app/models/comment.rb", "  alias_method :first_word, :sort_word\n", "  def first_word\n    \"first\"\n  end\n")
}

/// The issue's own model with `labelled` as its module.
fn labelled_by(labelled: &str, article: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/concerns/labelled.rb", labelled)
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", &format!("class Article < ApplicationRecord\n  include Labelled\n{article}"))
}

const CONCERN: &str = "module Labelled\n  extend ActiveSupport::Concern\n\n  def label\n    \"x\"\n  end\nend\n";

/// What no copy of the method can answer, each with the words of its error.
pub fn refused() -> Vec<(&'static str, emit_and_run::Overlay)> {
    vec![
        ("reaches no method another module", labelled_by("module Labelled\n  def title\n    super\n  end\nend\n", "")),
        (
            "passes `Labelled#label` a block",
            labelled_by("module Labelled\n  def label\n    yield\n  end\nend\n", "  def label\n    super { \"x\" }\n  end\n"),
        ),
        (
            "reads `Labelled::STAMP`, which holds no literal",
            labelled_by("module Labelled\n  STAMP = Time.now.to_s\n  def label\n    STAMP\n  end\nend\n", ""),
        ),
        (
            "reads `Labelled::NAMES`, which holds no literal",
            labelled_by("module Labelled\n  NAMES = []\n  def label\n    NAMES << \"x\"\n    \"x\"\n  end\nend\n", ""),
        ),
        (
            "`Labelled`'s methods stand ahead of `Article`'s own",
            labelled_by(CONCERN, "  def label\n    \"own\"\n  end\n").edit("app/models/article.rb", "  include Labelled\n", "  prepend Labelled\n"),
        ),
        ("whether an object includes `Labelled`", labelled_by(CONCERN, "  def labelled\n    is_a?(Labelled) || self.is_a?(Labelled)\n  end\n")),
        (
            "`Labelled` includes `Comparable`, which is not a module of the app",
            labelled_by("module Labelled\n  include Comparable\n  def label\n    \"label #{title}\"\n  end\nend\n", ""),
        ),
    ]
}
