//! Regression tests for PR #46:
//! 1. `grouped_options_for_select` is qualified as a framework view helper and
//!    implemented on `ActionView::ViewHelpers` (supporting Hash and Array
//!    groups, `prompt:`, `divider:`, and safe option markup).
//! 2. `ActiveSupport::Digest.hexdigest` provides Rails' 32-hex-char SHA-256
//!    digest on CRuby.
//! 3. `ActiveRecord::Base#values_at(*methods)` and
//!    `ActiveRecord::Connection#select_one(sql)` match Rails' ActiveRecord API.
//! 4. `TestBase` provides `assert_in_delta`, `refute_in_delta`,
//!    `assert_in_epsilon`, `assert_predicate`, `refute_predicate`,
//!    `assert_not_predicate`, `assert_not_empty`, `assert_not_includes`, and
//!    `assert_not_same`; `_test_db_path` handles concurrent `Dir.mkdir("tmp")`
//!    without raising `Errno::EEXIST`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const GROUPED_VIEW: &str = r##"<select id="grouped_hash"><%= grouped_options_for_select({ "Team <A>" => [["Alpha", "a"], ["Beta", "b"]], "Team B" => [["Gamma", "g"]] }, "b", prompt: "Choose") %></select>
<select id="grouped_arr"><%= grouped_options_for_select([["First", ["x", "y"]], ["Second", [["Zed", "z"]], { disabled: true }]], "z") %></select>
<p id="digest"><%= ActiveSupport::Digest.hexdigest("hello") %></p>
"##;

const GROUPED_CONTROLLER: &str = r##"class GroupedPagesController < ApplicationController
  def show
    render template: "articles/grouped_page"
  end
end
"##;

const TEST_HELPER_SRC: &str = r##"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

class ActiveSupport::TestCase
end
"##;

const ASSERTIONS_TEST: &str = r##"require "test_helper"

class ExtraAssertionsAndArMethodsTest < ActiveSupport::TestCase
  test "values_at, select_one, ActiveSupport::Digest, and minitest assertions" do
    article = Article.create!(title: "Alpha", body: "body text long enough")

    assert_equal ["Alpha", "body text long enough"], article.values_at(:title, :body)

    row = ActiveRecord::Base.connection.select_one("SELECT title, body FROM articles WHERE id = #{article.id}")
    assert_equal "Alpha", row["title"]
    assert_nil ActiveRecord::Base.connection.select_one("SELECT title FROM articles WHERE id = -999")

    hex = ActiveSupport::Digest.hexdigest("hello")
    assert_equal 32, hex.length
    assert_equal "2cf24dba5fb0a30e26e83b2ac5b9e29e", hex

    assert_in_delta 1.0, 1.0005, 0.001
    refute_in_delta 1.0, 1.05, 0.001
    assert_in_epsilon 100.0, 100.05, 0.001
    assert_predicate [], :empty?
    refute_predicate [1], :empty?
    assert_not_predicate [1], :empty?
    assert_not_empty [1]
    assert_not_includes [1, 2], 3
    assert_not_same "abc", +"abc"
    assert_path_exists __FILE__
    assert_path_exists Pathname.new(__FILE__)
    missing = "#{__FILE__}.nonexistent_path_check"
    refute_path_exists missing
    refute_path_exists Pathname.new(missing)
    assert_raises(RuntimeError) { assert_path_exists missing }
    assert_raises(RuntimeError) { refute_path_exists __FILE__ }
  end
end
"##;

#[test]
fn grouped_options_for_select_and_digest_in_view() {
    let run = emit_and_run::real_blog()
        .write("app/views/articles/grouped_page.html.erb", GROUPED_VIEW)
        .write("app/controllers/grouped_pages_controller.rb", GROUPED_CONTROLLER)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/grouped_pages\", to: \"grouped_pages#show\"\n",
        )
        .run_ruby(
            r##"
require_relative "app/controllers/grouped_pages_controller"
ctrl = GroupedPagesController.new
ActionController::Current.controller = ctrl
ctrl.show
html = ctrl.response_body.to_s

raise "expected prompt option: #{html}" unless html.include?(%(<option value="">Choose</option>))
raise "expected escaped optgroup label: #{html}" unless html.include?(%(<optgroup label="Team &lt;A&gt;">))
raise "expected selected Beta option: #{html}" unless html.include?(%(selected="selected" value="b">Beta</option>))
raise "expected disabled optgroup: #{html}" unless html.include?(%(<optgroup label="Second" disabled="disabled">))
raise "expected selected Zed option: #{html}" unless html.include?(%(selected="selected" value="z">Zed</option>))
raise "expected SHA256-32 digest: #{html}" unless html.include?("<p id=\"digest\">2cf24dba5fb0a30e26e83b2ac5b9e29e</p>")

puts "pr46_view_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "pr46_view_ok\n");
}

#[test]
fn ar_values_at_select_one_digest_and_assertions() {
    let run = emit_and_run::real_blog()
        .write("test/test_helper.rb", TEST_HELPER_SRC)
        .write("test/models/extra_assertions_and_ar_methods_test.rb", ASSERTIONS_TEST)
        .run_test("test/models/extra_assertions_and_ar_methods_test.rb");
    run.assert_passes();
}
