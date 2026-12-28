//! `pluck` and `order` of a String the program holds, and `sum` of a column it picks: `TEST` passes unchanged in the same app
//! under Rails 8.1.4, on SQLite, but for the functions of no column, which are refused here.

use super::emit_and_run;

pub const TEST_PATH: &str = "test/models/picked_columns_test.rb";

const REPORT: &str = r##"class Report
  def self.pluck(text) = Article.where("id > 0").pluck(text)
  def self.pick(text) = Article.where("id > 0").pick(text)
  def self.order(text) = Article.where("id > 0").order(text).map { |article| article.id }
  def self.sum(name) = Article.where("id > 0").sum(name)
end
"##;

const TEST: &str = r##"require "test_helper"

class PickedColumnsTest < ActiveSupport::TestCase
  setup do
    Comment.delete_all
    Article.delete_all
    Article.create!(id: 1, title: "b", body: "a body long enough")
    Article.create!(id: 2, title: "A", body: "a body long enough")
    Article.create!(id: 3, title: "c", body: "a body long enough")
  end

  test "pluck takes the Strings Rails takes" do
    assert_equal ["b", "A", "c"], Report.pluck("title")
    assert_equal ["b", "A", "c"], Report.pluck("\"title\"")
    assert_equal ["b", "A", "c"], Report.pluck("\"articles\".\"title\"")
    assert_equal ["b", "A", "c"], Report.pluck("title AS name")
    assert_equal [["b", 1], ["A", 2], ["c", 3]], Report.pluck("title, id")
    assert_equal [["b", 1], ["a", 2], ["c", 3]], Report.pluck("lower(title) t,articles.id")
    assert_equal ["B", "A", "C"], Report.pluck("upper(lower(title))")
    assert_equal ["b", 1], Report.pick("title, id")
  end

  test "order takes the Strings Rails takes" do
    assert_equal [2, 1, 3], Report.order("title")
    assert_equal [2, 1, 3], Report.order("title COLLATE nocase")
    assert_equal [3, 1, 2], Report.order("\"title\" collate \"NOCASE\" desc, id")
    assert_equal [3, 2, 1], Report.order("\"articles\".\"id\" DESC")
    assert_equal [2, 1, 3], Report.order("lower(upper(title))")
  end

  test "neither takes SQL" do
    ["(SELECT 1)", "id; DROP TABLE articles", "id--", "id /* x */", "id + 1", "title) FROM articles --", "a'b", "id,", "lower(title, 1)",
     "CASE WHEN 1=1 THEN id ELSE title END", "id, (select 1)", "*", "title IS NULL", "a b c", "lower((title))"].each do |text|
      refused = 0
      begin
        Report.pluck(text)
      rescue StandardError
        refused += 1
      end
      begin
        Report.order(text)
      rescue StandardError
        refused += 1
      end
      assert_equal [text, 2], [text, refused]
    end
  end

  # Rails takes these: they name no column, and a request could make the database wait.
  test "a function of no column is refused" do
    ["sleep()", "pg_sleep(9)", "abs(1)", "lower(sleep())"].each do |text|
      refused = 0
      begin
        Report.pluck(text)
      rescue ArgumentError
        refused += 1
      end
      begin
        Report.order(text)
      rescue ArgumentError
        refused += 1
      end
      assert_equal [text, 2], [text, refused]
    end
  end

  test "the sum of a picked column is of the column's type" do
    assert_equal "6", Report.sum("id").to_s
    assert_equal "6", Report.sum(:id).to_s
    assert_equal "6", Report.sum("articles.id").to_s
    assert_equal "9", Report.sum("id + 1").to_s
    Article.delete_all
    assert_equal "0", Report.sum("id").to_s
  end
end
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/report.rb", REPORT).write(TEST_PATH, TEST)
}
