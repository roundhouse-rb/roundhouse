//! #1719: what Ruby lets share one place and Rust gives one type: an argument left to its default, `nil` or a nested
//! Hash beside a value, `flag && "x"`, a `case` with no `else`, a method that answers a String or nil.
//!
//! The answers are Rails 8.1.4's for the same model test.

use super::emit_and_run;

const METHODS: &str = r##"
  LIMIT = 5

  def self.with_defaults(name, size = 3, label = "x", mark = :m, any = "any", none = nil, limit = LIMIT)
    "#{name}/#{size}/#{label}/#{mark}/#{any}/#{none.nil?}/#{limit}"
  end

  def line(text, sep = "-", times = 2)
    "#{text}#{sep}#{times}"
  end

  def omitted_report
    size = "outer"
    text = Article.with_defaults("n") + Article.with_defaults("n", 4) + Article.with_defaults("n", 4, "y", :q, 7, "z")
    text + line("a") + line("b", "+") + self.line(size)
  end

  def self.shown(value)
    value.nil? ? "nil" : value.to_s
  end

  def self.shown_at(opts, key)
    shown(opts[key])
  end

  def self.names(list)
    list.map { |x| x.to_s }.join(",")
  end

  def self.names_or_none(list = nil)
    return "none" if list.nil?
    names(list)
  end

  def bump
    self.title = "#{title}!"
    true
  end

  def boxed_report
    self.title = "One"
    count = 2
    words = ["x", "y"]
    held = { n: count, ok: false, none: nil, list: words, inner: { a: nil, b: [1, "z"] } }
    reads = [Article.shown_at(held, :n), Article.shown_at(held, :ok), Article.shown_at(held, :none), Article.shown_at(held, :gone)]
    inline = [Article.shown_at({}, :a), Article.shown_at({ a: false, b: 1 }, :a), Article.shown_at({ a: title && "yes" }, :a), Article.shown_at({ a: (5 if title.nil?) }, :a)]
    flag = count > 1
    kept = flag && "kept"
    asked = [Article.shown(flag && "hot"), Article.shown(!flag && "cold"), Article.shown(("rtl" if !flag)), Article.shown(kept)]
    once = [Article.shown(bump && "hit"), Article.shown(!bump || "miss"), Article.shown_at({ a: (bump && 4), b: nil }, :a)]
    "#{reads.join(",")}|#{inline.join(",")}|#{asked.join(",")}|#{once.join(",")}|#{title}"
  end

  def self.list_report
    parts = [42, "a", nil, false]
    names = ["p", "q"]
    gaps = ["a", nil]
    "#{Article.names(parts)}|#{Article.names([1.5, :b, nil])}|#{gaps.map { |g| g.nil?.to_s }.join(",")}|#{Article.names_or_none(names)}|#{Article.names_or_none([1, "b"])}|#{Article.names_or_none}|#{names.join}"
  end

  def field(name)
    case name
    when :id then id
    when :title then title
    end
  end

  def kind(value)
    case value
    when 1 then "one"
    when "a" then "letter"
    when true then "yes"
    else "other"
    end
  end

  def word(n)
    case n
    when 1
      text = "one"
      text + "!"
    when 2 then nil
    when 3 then (n > 5 ? "big" : "small")
    when 4 then Article.found(false)
    end
  end

  def case_report
    kinds = [kind(1), kind(1.0), kind("a"), kind(true), kind(false), kind(nil), kind("1")]
    "#{field(:title)}|#{field(:gone).nil?}|#{kinds.join(",")}|#{word(1)}|#{word(2).nil?}|#{word(3)}|#{word(4).nil?}|#{word(9).nil?}"
  end

  def self.found(flag)
    return nil unless flag
    "found"
  end

  def self.counted(flag)
    flag ? 3 : nil
  end

  def self.option_report
    a = Article.found(true)
    b = Article.found(false)
    text = "found"
    strings = [a == text, text == b, a == b, "found" == Article.found(true), "found" != Article.found(false)]
    numbers = [Article.counted(true) == 3, Article.counted(false) == 3, 3 != Article.counted(false), Article.counted(false).nil?]
    "#{strings.map { |x| x.to_s }.join(",")}|#{numbers.map { |x| x.to_s }.join(",")}|#{Article.found(true)}|#{Article.found(false)}|"
  end

  def self.strict(n)
    raise ArgumentError, "bad #{n}" if n < 0
    n + 1
  end

  def self.kept_report
    err = nil
    begin
      Article.strict(-1)
    rescue ArgumentError => e
      err = e
    end
    none = nil
    begin
      Article.strict(1)
    rescue ArgumentError => e
      none = e
    end
    total = 0
    text = begin
      total = total + 1
      "w#{total}"
    end
    begin
      step = 2
      step + 1
    end
    "#{err.message}|#{err.nil?}|#{none.nil?}|#{text}#{total}|#{step}|#{listed}"
  end

  def self.counts(values = [1, 2])
    values.nil? ? "none" : values.map { |v| v.to_s }.join("+")
  end

  def self.listed
    counts + counts(nil) + counts([3]) + options({ a: 1, b: "x" }) + options
  end

  def self.options(values = nil)
    values.nil? ? "none" : values.length.to_s
  end
"##;

const SIGNATURES: &str = "class Article < ApplicationRecord
  def self.with_defaults: (String name, ?Integer size, ?String label, ?Symbol mark, ?untyped any, ?String? none, ?Integer limit) -> String
  def line: (String text, ?String sep, ?Integer times) -> String
  def omitted_report: () -> String
  def self.shown: (untyped value) -> String
  def self.shown_at: (Hash[Symbol, untyped] opts, Symbol key) -> String
  def self.names: (Array[untyped] list) -> String
  def self.names_or_none: (?Array[untyped]? list) -> String
  def bump: () -> bool
  def boxed_report: () -> String
  def self.list_report: () -> String
  def field: (untyped name) -> untyped
  def kind: (untyped value) -> String
  def word: (Integer n) -> String?
  def case_report: () -> String
  def self.found: (bool flag) -> String?
  def self.counted: (bool flag) -> Integer?
  def self.option_report: () -> String
  def self.strict: (Integer n) -> Integer
  def self.kept_report: () -> String
  def self.counts: (?Array[Integer]? values) -> String
  def self.listed: () -> String
  def self.options: (?Hash[Symbol, String | Integer]? values) -> String
end
";

const TEST: &str = r##"require "test_helper"

class ArticleTest < ActiveSupport::TestCase
  test "value slots omitted arguments" do
    assert_equal "n/3/x/m/any/true/5n/4/x/m/any/true/5n/4/y/q/7/false/5a-2b+2outer-2", articles(:one).omitted_report
  end

  test "value slots boxed parts" do
    article = articles(:one)
    assert_equal "2,false,nil,nil|nil,false,yes,nil|hot,false,nil,kept|hit,miss,4|One!!!", article.boxed_report
  end

  test "value slots lists" do
    assert_equal "42,a,,false|1.5,b,|false,true|p,q|1,b|none|pq", Article.list_report
  end

  test "value slots cases" do
    assert_equal "Getting Started with Rails|true|one,one,letter,yes,other,other,other|one!|true|small|true|true", articles(:one).case_report
  end

  test "value slots options" do
    assert_equal "true,false,false,true,true|true,false,true,true|found||", Article.option_report
  end

  test "value slots kept exceptions" do
    assert_equal "bad -1|false|true|w11|2|1+2none32none", Article.kept_report
    err = assert_raises(ArgumentError) { Article.strict(-2) }
    assert_equal "bad -2", err.message
  end
end
"##;

const UNSAVED_TEST: &str = r##"  test "value slots unsaved ids" do
    get new_article_url
    assert_select "#new_article"
    assert_select "#edit_article"
  end

  test "should get new" do
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/article.rb", "  validates :title, presence: true\n", &format!("  validates :title, presence: true\n{METHODS}"))
        .edit("app/views/articles/new.html.erb", "<h1", "<p id=\"<%= dom_id(@article) %>\"></p><p id=\"<%= dom_id(@article, :edit) %>\"></p>\n<h1")
        .edit("test/controllers/articles_controller_test.rb", "  test \"should get new\" do\n", UNSAVED_TEST)
        .write("sig/article.rbs", SIGNATURES)
        .write("test/models/article_test.rb", TEST)
}
