//! Core Array, Hash, String and Integer calls a strict target's own method of the name answers otherwise (#604, #602).
//!
//! Each row is a class method of real-blog's Article. The answers are CRuby's: `tests/core_calls_strict.rs` runs the same rows on it.

use super::emit_and_run;
use roundhouse::project::BuildTarget::{self, CSharp, Crystal, Elixir, Go, Kotlin, Python, Rust, Typescript};

pub struct Row {
    pub name: &'static str,
    pub body: &'static str,
    pub returns: &'static str,
    /// The answer as Ruby source.
    pub answer: &'static str,
    /// The targets with no translation, which report the call. Swift reports most of them (`tests/core_calls_strict.rs`).
    pub refused: &'static [BuildTarget],
}

const fn row(name: &'static str, body: &'static str, returns: &'static str, answer: &'static str) -> Row {
    Row { name, body, returns, answer, refused: &[] }
}

const fn refused(row: Row, refused: &'static [BuildTarget]) -> Row {
    Row { refused, ..row }
}

/// #604: the target has a method of the name, and it means something else.
pub const NATIVE: &[Row] = &[
    row("sort_read", "[10, 9, 1].sort[1].to_s", "String", r#""9""#),
    row("sort_numbers", "[10, 9, -1].sort.join(\",\")", "String", r#""-1,9,10""#),
    row("sort_words", "[\"b\", \"é\", \"a\", \"B\"].sort.join(\",\")", "String", r#""B,a,b,é""#),
    row("sort_copies", "a = [3, 1, 2]\n    b = a.sort\n    c = a.sort { |x, y| y <=> x }\n    \"#{a.join}/#{b.join}/#{c.join}\"", "String", r#""312/123/321""#),
    row("sort_block", "[3, 1, 20].sort { |x, y| y <=> x }.join(\",\")", "String", r#""20,3,1""#),
    row("sort_block_words", "[\"b\", \"a\", \"c\"].sort { |x, y| y <=> x }.join(\",\")", "String", r#""c,b,a""#),
    row("sort_block_two_keys", "[\"b\", \"aa\", \"a\"].sort { |a, b| a.length == b.length ? a <=> b : a.length <=> b.length }.join(\",\")", "String", r#""a,b,aa""#),
    row("sort_by_length", "[\"bb\", \"a\", \"ccc\"].sort_by { |s| -s.length }.join(\",\")", "String", r#""ccc,bb,a""#),
    row("sort_by_word", "[\"z\", \"é\", \"a\"].sort_by { |s| s }.join(\",\")", "String", r#""a,z,é""#),
    row("compare", "\"#{1 <=> 2}#{\"b\" <=> \"a\"}#{(2 <=> 1) * -5}\"", "String", r#""-11-5""#),
    row("append_size", "a = [1]\n    size = (a << 2).size\n    \"#{size}/#{a.join(\",\")}\"", "String", r#""2/1,2""#),
    row("append_chain", "a = [1]\n    a << 2 << 3\n    a.join(\",\")", "String", r#""1,2,3""#),
    row("append_chain_value", "a = [7]\n    (a << a.size << a.size).join(\",\")", "String", r#""7,1,2""#),
    row("append_chain_reads", "a = [7]\n    a << a.size << a.size\n    a.join(\",\")", "String", r#""7,1,2""#),
    row("append_branch", "a = [1]\n    if a.size == 2\n      a << 5\n    else\n      a << 6 << 7\n    end\n    a.join(\",\")", "String", r#""1,6,7""#),
    row("append_text", "s = +\"a\"\n    size = (s << \"b\").length\n    \"#{s}#{size}\"", "String", r#""ab2""#),
    row("push_size", "a = [1]\n    a.push(2).size", "Integer", "2"),
    row("append_words", "a = [\"p\"]\n    a << \"q\"\n    a.push(\"r\")\n    a << \"s\" if a.include?(\"p\")\n    \"#{a.join(\",\")}/#{a.first}/#{a.length}\"", "String", r#""p,q,r,s/p/4""#),
    row("first_and_last", "a = [\"p\"]\n    a << \"q\"\n    b = [3, 4]\n    \"#{a.first}#{a.last}#{b.first}#{b.last}#{a.first == \"p\"}#{b.last == 3}\"", "String", r#""pq34truefalse""#),
    row("text_of_booleans", "a = [1]\n    full = a.any?\n    \"#{full}#{a.empty?}#{!full}#{a.size == 1 && full}\"", "String", r#""truefalsefalsetrue""#),
    refused(row("text_of_maybe_booleans", "a = [true]\n    b = [1]\n    \"#{a.first} #{a.first} #{case b.size\n    when 1 then true\n    else false\n    end}\"", "String", r#""true true true""#), &[Typescript, Python]),
    row("append_words_value", "a = [\"p\"]\n    b = (a << \"q\")\n    \"#{a.join}#{b.join}\"", "String", r#""pqpq""#),
    row("gsub_text", "\"hello\".gsub(\"l\", \"L\")", "String", r#""heLLo""#),
    row("gsub_regexp", "\"hello\".gsub(/l+/, \"L\")", "String", r#""heLo""#),
    row("gsub_dot", "\"a.b.c\".gsub(\".\", \"-\")", "String", r#""a-b-c""#),
    row("gsub_dollar", "\"a.b\".gsub(\".\", \"$&\")", "String", r#""a$&b""#),
    row("gsub_regexp_dollar", "\"a.b\".gsub(/b/, \"$1$$\")", "String", r#""a.$1$$""#),
    row("gsub_groups", "\"john smith\".gsub(/(\\w+) (\\w+)/, \"\\\\2 \\\\1\")", "String", r#""smith john""#),
    row("gsub_whole_match", "\"abc\".gsub(/b/, \"[\\\\0]\")", "String", r#""a[b]c""#),
    row("gsub_group_then_digit", "\"ab1\".gsub(/(b)/, \"\\\\10\")", "String", r#""ab01""#),
    row("gsub_absent_group", "\"ab\".gsub(/a/, \"[\\\\1]\")", "String", r#""[]b""#),
    row("gsub_backslash", "\"a/b\".gsub(\"/\", \"\\\\\\\\\")", "String", r#""a\\b""#),
    row("gsub_empty", "\"ab\".gsub(\"\", \"-\")", "String", r#""-a-b-""#),
    row("gsub_value", "with = \"$&\"\n    \"a.b\".gsub(\".\", with) + \"a.b\".gsub(/b/, with)", "String", r#""a$&ba.$&""#),
    row("sub_first", "\"a.b.b\".sub(\"b\", \"$&\") + \"abc.d\".sub(\".\", \"-\")", "String", r#""a.$&.babc-d""#),
    row("sub_regexp", "\"aXbX\".sub(/(X)/, \"<\\\\1>\") + \"aXbX\".sub(/X/, \"$1\")", "String", r#""a<X>bXa$1bX""#),
    row("join_numbers", "[1, 2].join(\"-\") + [1, 2].join", "String", r#""1-212""#),
    row("join_booleans", "[true, false].join(\",\")", "String", r#""true,false""#),
    refused(row("join_nils", "[1, nil, 3].join(\"-\")", "String", r#""1--3""#), &[Rust]),
    refused(row("join_words_and_nil", "[\"a\", nil, \"b\"].join(\"-\")", "String", r#""a--b""#), &[Rust, Go]),
    refused(row("join_floats", "[1.0, 2.5].join(\",\")", "String", r#""1.0,2.5""#), &[Rust, Go, Typescript, CSharp]),
    refused(row("join_nested", "[[1, 2], [3]].join(\"-\")", "String", r#""1-2-3""#), &[Rust, Go, Typescript, CSharp, Python, Crystal, Elixir, Kotlin]),
    row("join_by_star", "[1, 2] * \",\"", "String", r#""1,2""#),
    row("text_times", "s = \"ab\"\n    \"#{s * 2}#{\"-\" * 0}\"", "String", r#""abab""#),
    row("text_times_plus", "\"a\" * 2 + \"b\" * 3", "String", r#""aabbb""#),
    row("power", "b = 2\n    \"#{b.pow(3)}/#{b ** 10}/#{b.pow(0)}\"", "String", r#""8/1024/1""#),
    refused(row("power_modulus", "b = 3\n    b.pow(4, 5)", "Integer", "1"), &[Rust, Go, Typescript, CSharp, Crystal, Elixir, Kotlin]),
    row("hash_read", "{ \"a\" => 1 }[\"a\"]", "Integer?", "1"),
    row("hash_miss", "h = { \"a\" => 1 }\n    h[\"z\"]", "Integer?", "nil"),
    row("hash_miss_asked", "h = { \"a\" => 0 }\n    \"#{h[\"z\"].nil? ? \"nil\" : \"hit\"}#{h[\"a\"].nil? ? \"nil\" : \"hit\"}\"", "String", r#""nilhit""#),
    row("array_read", "[10, 9, 1].sort[1]", "Integer?", "9"),
    row("array_miss", "xs = [10, 9]\n    xs[7]", "Integer?", "nil"),
    row("array_from_end", "xs = [10, 9]\n    i = -1\n    xs[i]", "Integer?", "9"),
];

/// #602: the target has no method of the name.
pub const MISSING: &[Row] = &[
    row("join_empty", "numbers = [1].select { |n| n > 4 }\n    \"<#{numbers.join(\"-\")}>\"", "String", r#""<>""#),
    row("sum_numbers", "[3, 1, 2].sum", "Integer", "6"),
    row("sum_empty", "numbers = [1].select { |n| n > 4 }\n    numbers.sum", "Integer", "0"),
    row("sum_floats", "([0.1, 0.2, 0.3].sum == 0.6).to_s", "String", r#""true""#),
    row("sum_block", "[\"a\", \"bbb\"].sum { |s| s.length }", "Integer", "4"),
    row("sum_in_infix", "2 * [1, 2].sum - [3].sum", "Integer", "3"),
    row("greatest", "[3, 1, 2].max", "Integer", "3"),
    row("least", "[3, 1, 2].min", "Integer", "1"),
    row("greatest_of_none", "numbers = [1].select { |n| n > 4 }\n    numbers.max.nil? ? \"nil\" : \"some\"", "String", r#""nil""#),
    row("greatest_of_some", "numbers = [3, 1, 2]\n    top = numbers.max\n    top.nil? ? \"nil\" : top.to_s", "String", r#""3""#),
    refused(row("greatest_word", "[\"b\", \"ab\"].max + [\"b\", \"ab\"].min", "String", r#""bab""#), &[Typescript]),
    row("first_ones", "[1, 2, 3].first(2).join(\",\") + \"/\" + [1, 2, 3].first(9).join(\",\")", "String", r#""1,2/1,2,3""#),
    row("last_ones", "[1, 2, 3].last(2).join(\",\") + \"/\" + [1, 2, 3].last(0).join(\",\")", "String", r#""2,3/""#),
    row("first_by_value", "n = 2\n    [1, 2, 3].first(n).join(\",\") + \"/\" + [1, 2, 3].last(n).join(\",\") + \"/\" + [1, 2, 3].drop(n).join(\",\")", "String", r#""1,2/2,3/3""#),
    row("take_and_drop", "[1, 2, 3].take(2).join(\",\") + \"/\" + [1, 2, 3].drop(2).join(\",\")", "String", r#""1,2/3""#),
    row("select_some", "[5, 1, 7].select { |n| n > 4 }.join(\",\")", "String", r#""5,7""#),
    row("reject_some", "[5, 1, 7].reject { |n| n > 4 }.join(\",\")", "String", r#""1""#),
    row("select_nested", "xs = [1, 2, 3]\n    xs.select { |x| xs.select { |y| y > x }.size > 0 }.size", "Integer", "2"),
    row("sum_nested", "[[1, 2], [3]].map { |xs| xs.sum }.join(\",\")", "String", r#""3,3""#),
    refused(row("hash_pairs", "{ \"b\" => 1, \"a\" => 2 }.map { |k, v| \"#{k}=#{v}\" }.join(\",\")", "String", r#""b=1,a=2""#), &[Rust, Go, Elixir]),
    refused(row("hash_values", "h = { \"b\" => 1, \"a\" => 2 }\n    h.map { |k, v| v * 2 }.sum", "Integer", "6"), &[Rust, Go, Elixir]),
    row("abs_literal", "7.abs + -7.abs", "Integer", "14"),
    row("abs_infix", "a = 3\n    b = 5\n    10 - (a - b).abs", "Integer", "8"),
    row("abs_float", "f = -2.5\n    (f.abs == 2.5).to_s", "String", r#""true""#),
    row("intersection", "([3, 1, 1, 2] & [1, 3]).join(\",\") + \"/\" + ([1, 2] & [2, 3]).size.to_s", "String", r#""3,1/1""#),
    row("union", "([2, 1, 2] | [3, 1]).join(\",\") + \"/\" + ([\"a\", \"b\"] | [\"b\", \"c\"]).join(\",\")", "String", r#""2,1,3/a,b,c""#),
    row("difference", "([1, 2, 2, 3] - [2]).join(\",\") + \"/\" + ([1, 2, 3] - [2]).size.to_s", "String", r#""1,3/2""#),
    row("concat", "a = [1]\n    b = a + [2, 3]\n    \"#{a.size}#{b.size}#{([] + a).size}\"", "String", r#""131""#),
    row("repeat", "([1, 2] * 2).join(\",\") + ([[1], [2]] * 2).size.to_s", "String", r#""1,2,1,24""#),
    row("operators", "([1] + [2, 3] - [1]).first(1).sum", "Integer", "2"),
    refused(row("compact_sum", "[nil, 1, 2].compact.sum", "Integer", "3"), &[Rust, Go, CSharp]),
];

/// Not on Elixir and Go, whose emit has no `rescue` that is a value: `f(-1)` raises there too.
pub const RAISES: &[Row] = &[
    row("first_negative", "n = -1\n    begin\n      [1, 2].first(n).size.to_s\n    rescue => e\n      \"raised\"\n    end", "String", r#""raised""#),
    row("last_negative", "n = -1\n    begin\n      [1, 2].last(n).size.to_s\n    rescue => e\n      \"raised\"\n    end", "String", r#""raised""#),
    row("drop_negative", "n = -1\n    begin\n      [1, 2].drop(n).size.to_s\n    rescue => e\n      \"raised\"\n    end", "String", r#""raised""#),
    row("times_negative", "n = -1\n    begin\n      \"ab\" * n\n    rescue => e\n      \"raised\"\n    end", "String", r#""raised""#),
];

fn methods(rows: &[&Row]) -> String {
    rows.iter().map(|r| format!("\n  def self.{}\n    {}\n  end\n", r.name, r.body)).collect()
}

/// Asks a nilable answer in the app: a strict target's test does not compare one.
fn asked(row: &Row) -> Option<String> {
    (row.returns == "Integer?").then(|| {
        format!("\n  def self.{0}_text\n    found = Article.{0}\n    found.nil? ? \"nil\" : found.to_s\n  end\n", row.name)
    })
}

/// real-blog with the rows and one test that reads each.
pub fn app(rows: &[&Row]) -> emit_and_run::Overlay {
    let last = "  validates :body, presence: true, length: { minimum: 10 }\n";
    let asked: String = rows.iter().filter_map(|r| asked(r)).collect();
    let mut signatures = String::from("class Article < ApplicationRecord\n");
    let mut test = String::from("require \"test_helper\"\n\nclass ArticleTest < ActiveSupport::TestCase\n");
    for r in rows {
        signatures.push_str(&format!("  def self.{}: () -> {}\n", r.name, r.returns));
        let (suffix, answer) = if r.returns == "Integer?" { ("_text", format!("\"{}\"", r.answer)) } else { ("", r.answer.to_string()) };
        if !suffix.is_empty() {
            signatures.push_str(&format!("  def self.{}_text: () -> String\n", r.name));
        }
        test.push_str(&format!("  test \"core calls {0}\" do\n    found = Article.{0}{suffix}()\n    assert_equal {answer}, found\n  end\n\n", r.name));
    }
    signatures.push_str("end\n");
    test.push_str("end\n");
    emit_and_run::real_blog()
        .edit("app/models/article.rb", last, &format!("{last}{}{asked}", methods(rows)))
        .write("sig/app/models/article.rbs", &signatures)
        .write("test/models/article_test.rb", &test)
}

/// The rows `target` translates.
pub fn rows(target: BuildTarget) -> Vec<&'static Row> {
    let raises = if matches!(target, Elixir | Go) { &[] } else { RAISES };
    NATIVE.iter().chain(MISSING).chain(raises).filter(|r| !r.refused.contains(&target)).collect()
}
