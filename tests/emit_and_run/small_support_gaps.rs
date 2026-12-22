//! `distance_of_time_in_words` of a number of seconds or a Duration,
//! `Rails.root` files read with `binread`, and `has_attribute?` of a value
//! only the query selects. The tests pass unchanged in the generated blog on
//! Rails 8.1 (`bin/rails test`).

use super::emit_and_run;

const FILE: &str = "test/controllers/spans_controller_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/span\", to: \"spans#show\"\n",
        )
        .write(
            "app/helpers/spans_helper.rb",
            r#"module SpansHelper
  def lasting(seconds)
    distance_of_time_in_words(seconds)
  end

  def between(from, to)
    distance_of_time_in_words(from, to)
  end
end
"#,
        )
        .write("app/controllers/spans_controller.rb", "class SpansController < ApplicationController\n  def show\n  end\nend\n")
        .write("app/views/spans/show.html.erb", "<p><%= lasting(95) %>, <%= lasting(7200) %>, <%= lasting(15.minutes) %></p>\n<p><%= between(0, 15.minutes) %>, <%= between(3.hours, 0) %>, <%= between(Time.at(0), Time.at(95)) %></p>\n")
        .write(
            "app/models/reading.rb",
            r#"class Reading
  def self.mark = Rails.root.join("mark.txt").binread

  def self.known
    article = Article.select("articles.*", "articles.id + 10 AS shifted").order(:id).first
    [ article.has_attribute?(:shifted), article.has_attribute?(:body), article.has_attribute?(:nope), Article.first.has_attribute?(:shifted) ]
  end

  def self.known_of_a_part
    article = Article.select("articles.id, articles.id + 10 AS shifted").order(:id).first
    [ article.has_attribute?(:shifted), article.has_attribute?(:id), article.has_attribute?(:body), article.shifted - article.id ]
  end
end
"#,
        )
        .write(
            FILE,
            r#"require "test_helper"

class SpansControllerTest < ActionDispatch::IntegrationTest
  test "a number of seconds is a duration" do
    get "/span"
    assert_response :success
    assert_includes response.body, "<p>2 minutes, about 2 hours, 15 minutes</p>"
    assert_includes response.body, "<p>15 minutes, about 3 hours, 2 minutes</p>"
  end

  test "a file under Rails.root is read as bytes" do
    File.write("mark.txt", "a mark\n")
    assert_equal "a mark\n", Reading.mark
  ensure
    File.delete("mark.txt")
  end

  test "has_attribute? answers for a selected value" do
    assert_equal [ true, true, false, false ], Reading.known
    assert_equal [ true, true, false, 10 ], Reading.known_of_a_part
  end
end
"#,
        )
}

#[test]
fn small_gaps_in_the_support_library_are_filled() {
    app().run_test(FILE).assert_passes();
}
