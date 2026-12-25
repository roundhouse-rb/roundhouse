//! `to_json` escapes `<`, `>` and `&`, so a page can write its answer inside a `<script>`.
//! The expected values are Active Support 8.1.4's own.

use super::emit_and_run;

const MODEL: &str = r##"
  def self.to_json_got
    text = "</script>&\"é"
    maybe = ["a"].find { |x| x == "b" }
    [
      text.to_json,
      maybe.to_json,
      { t: text }.to_json,
      { "a<b" => 1 }.to_json,
      [text, { n: [text] }].to_json,
      [1.5, text.length].to_json,
      { t: text }.to_json(escape: false),
      JSON.generate([text]),
      to_json_given([text]),
      to_json_given([{ t: text }]),
      to_json_given([nil]),
    ]
  end

  # `values` is of several types, and what `first` answers of none known.
  def self.to_json_given(values) = to_json_first(values).to_json
  def self.to_json_first(values) = values.first
"##;

pub const SCRIPT: &str = r##"want = [
  "\"\\u003c/script\\u003e\\u0026\\\"é\"",
  "null",
  "{\"t\":\"\\u003c/script\\u003e\\u0026\\\"é\"}",
  "{\"a\\u003cb\":1}",
  "[\"\\u003c/script\\u003e\\u0026\\\"é\",{\"n\":[\"\\u003c/script\\u003e\\u0026\\\"é\"]}]",
  "[1.5,12]",
  "{\"t\":\"</script>&\\\"é\"}",
  "[\"</script>&\\\"é\"]",
  "\"\\u003c/script\\u003e\\u0026\\\"é\"",
  "{\"t\":\"\\u003c/script\\u003e\\u0026\\\"é\"}",
  "null",
]
got = Article.to_json_got
want.each_with_index { |value, i| raise "#{i}: want #{value}, got #{got[i]}" unless got[i] == value }
article = Article.new(title: "</script>&", body: "A body long enough to save.")
page = Views::Articles.show(article)
raise "page: #{page}" if page.scan("</script>").size != 1
puts "to_json escapes passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", &format!("class Article < ApplicationRecord\n{MODEL}"))
        .write(
            "app/views/articles/show.html.erb",
            "<script>var a = <%= raw @article.title.to_json %>; var b = <%= raw({ t: @article.title }.to_json) %>;</script>\n",
        )
}
