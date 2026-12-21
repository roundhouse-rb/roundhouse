//! Multiparameter keys (`attr(N)`) on real-blog's articles. Rails'
//! `permit(:title)` keeps `title(1)`, and assignment gives a String or
//! Text attribute the text of the parts Hash — `{1 => "short"}` (Ruby
//! 3.4's Hash#inspect) — which validations then see and a save writes.
//! The expected values are Rails 8.2.0.alpha's on Ruby 4.0.5 for the
//! same requests. A shape or attribute whose Rails value is not
//! reproduced is refused (a RuntimeError naming the gap) before the record
//! changes. A date, time or datetime attribute builds its value from the
//! parts, as Rails 8.1.4 does.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "    t.string \"title\"\n",
            "    t.string \"title\"\n    t.date \"published_on\"\n    t.time \"starts_at\"\n    t.datetime \"shown_at\"\n",
        )
        .edit(
            "app/controllers/articles_controller.rb",
            "params.expect(article: [ :title, :body ])",
            "params.expect(article: [ :title, :body, :published_on, :starts_at, :shown_at ])",
        )
}

const TEST: &str = r#"require "test_helper"

class MultiparameterControllerTest < ActionDispatch::IntegrationTest
  test "an update stores the cast of the parts, which validations see" do
    article = articles(:one)
    patch article_url(article), params: { article: { "body(1)" => "short" } }
    assert_redirected_to article_url(article)
    assert_equal "{1 => \"short\"}", article.reload.body
  end

  test "a create stores the cast of the parts" do
    assert_difference("Article.count") do
      post articles_url, params: { article: { "title(1)" => "T", body: "long enough body" } }
    end
    assert_equal "{1 => \"T\"}", Article.last.title
  end

  test "integer parts, and a blank part, are cast as Rails casts them" do
    article = articles(:one)
    patch article_url(article), params: { article: { "body(1i)" => "2026", "body(2)" => "", "body(3)" => "x y" } }
    assert_equal "{1 => 2026, 2 => nil, 3 => \"x y\"}", article.reload.body
  end

  test "a part Hash#inspect would escape is refused before anything changes" do
    article = articles(:one)
    assert_raises(RuntimeError) do
      patch article_url(article), params: { article: { "body(1)" => "say \"hi\" here" } }
    end
    assert_equal "Rails is a web application framework running on the Ruby programming language.", article.reload.body
  end

  test "a date, time and datetime attribute's parts build the value Rails builds" do
    article = articles(:one)
    patch article_url(article), params: { article: {
      "published_on(1i)" => "2026", "published_on(2i)" => "10", "published_on(3i)" => "25",
      "starts_at(4i)" => "09", "starts_at(5i)" => "30",
      "shown_at(1i)" => "2026", "shown_at(2i)" => "12", "shown_at(3i)" => "19", "shown_at(4i)" => "18", "shown_at(5i)" => "05"
    } }
    assert_redirected_to article_url(article)
    article.reload
    assert_equal "2026-10-25", article.published_on.to_s
    assert_equal "09:30", article.starts_at.strftime("%H:%M")
    assert_equal "2026-12-19 18:05", article.shown_at.strftime("%Y-%m-%d %H:%M")
  end

  # Every part blank (Rails assigns nil) stays refused, as for a String attribute: the params text cannot carry it.
  test "blank parts build nil, and a datetime's blank time is midnight" do
    article = articles(:one)
    patch article_url(article), params: { article: {
      "published_on(1i)" => "2026", "published_on(2i)" => "", "published_on(3i)" => "25",
      "shown_at(1i)" => "2026", "shown_at(2i)" => "1", "shown_at(3i)" => "2", "shown_at(4i)" => "", "shown_at(5i)" => ""
    } }
    article.reload
    assert_nil article.published_on
    assert_equal "2026-01-02 00:00", article.shown_at.strftime("%Y-%m-%d %H:%M")
  end

  test "a day past the month's end is the next month's, as Rails' Time.utc takes it" do
    article = articles(:one)
    patch article_url(article), params: { article: {
      "published_on(1i)" => "2026", "published_on(2i)" => "2", "published_on(3i)" => "30"
    } }
    assert_equal "2026-03-02", article.reload.published_on.to_s
  end

  test "hour 24 and second 60 carry into the next day and minute, as Rails' Time.utc takes them" do
    article = articles(:one)
    patch article_url(article), params: { article: {
      "shown_at(1i)" => "2026", "shown_at(2i)" => "12", "shown_at(3i)" => "31", "shown_at(4i)" => "24", "shown_at(5i)" => "00"
    } }
    assert_equal "2027-01-01 00:00:00", article.reload.shown_at.strftime("%F %T")
    patch article_url(article), params: { article: {
      "shown_at(1i)" => "2026", "shown_at(2i)" => "1", "shown_at(3i)" => "1", "shown_at(4i)" => "00", "shown_at(5i)" => "00", "shown_at(6i)" => "60"
    } }
    assert_equal "2026-01-01 00:01:00", article.reload.shown_at.strftime("%F %T")
  end

  test "a time's blank or partial date parts take 2000-01-01, as Rails reads a time column" do
    article = articles(:one)
    patch article_url(article), params: { article: {
      "starts_at(1i)" => "", "starts_at(2i)" => "", "starts_at(3i)" => "", "starts_at(4i)" => "09", "starts_at(5i)" => "30"
    } }
    assert_equal "09:30", article.reload.starts_at.strftime("%H:%M")
    patch article_url(article), params: { article: { "starts_at(1i)" => "2026", "starts_at(4i)" => "10", "starts_at(5i)" => "15" } }
    assert_equal "2000-01-01 10:15", article.reload.starts_at.strftime("%F %H:%M")
  end

  test "a datetime year past four digits is refused before anything changes" do
    article = articles(:one)
    assert_raises(RuntimeError) do
      patch article_url(article), params: { article: { "body(1)" => "short",
        "shown_at(1i)" => "10000", "shown_at(2i)" => "1", "shown_at(3i)" => "1", "shown_at(4i)" => "00", "shown_at(5i)" => "00" } }
    end
    assert_equal "Rails is a web application framework running on the Ruby programming language.", article.reload.body
  end

  test "an hour out of range is refused before anything changes, as Rails raises for it" do
    article = articles(:one)
    assert_raises(RuntimeError) do
      patch article_url(article), params: { article: { "body(1)" => "short",
        "shown_at(1i)" => "2026", "shown_at(2i)" => "1", "shown_at(3i)" => "1", "shown_at(4i)" => "25", "shown_at(5i)" => "00" } }
    end
    assert_equal "Rails is a web application framework running on the Ruby programming language.", article.reload.body
  end

  test "a datetime's time parts without its date are refused before anything changes" do
    article = articles(:one)
    assert_raises(RuntimeError) do
      patch article_url(article), params: { article: { "shown_at(4i)" => "07", "shown_at(5i)" => "15" } }
    end
    assert_nil article.reload.shown_at
  end
end
"#;

#[test]
fn multiparameter_keys_store_what_rails_stores_or_refuse() {
    app()
        .write("test/controllers/multiparameter_controller_test.rb", TEST)
        .run_test("test/controllers/multiparameter_controller_test.rb")
        .assert_passes();
}
