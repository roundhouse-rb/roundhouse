//! auction-rails' runtime contract (`support/auction_runtime_app.rs`), and
//! the integration-test surface its suite drives: a helper's
//! `distance_of_time_in_words_to_now` on the travelled clock, a String
//! `params:` posted form-urlencoded (its `submit_form`), and
//! `assert_select` text spanning an inline element. The integration test
//! passes unchanged in the generated blog on Rails 8.1.

use super::auction_runtime_app::{SCRIPT, app};
use super::emit_and_run;

#[test]
fn auction_model_runtime_matches_rails() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

const FILE: &str = "test/controllers/countdowns_controller_test.rb";

fn integration() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/countdown\", to: \"countdowns#show\"\n",
        )
        .write(
            "app/helpers/countdowns_helper.rb",
            "module CountdownsHelper\n  def time_left(at)\n    \"#{distance_of_time_in_words_to_now(at)} left\"\n  end\nend\n",
        )
        .write("app/controllers/countdowns_controller.rb", "class CountdownsController < ApplicationController\n  def show\n    @closes_at = Time.current + 3.days\n  end\nend\n")
        .write("app/views/countdowns/show.html.erb", "<p id=\"left\">Closes in <strong><%= time_left @closes_at %></strong> today</p>\n<p id=\"hidden\">Before<!-- a > secret -->After, x<span title=\"a > b\">y</span>: 2 &lt; 3</p>\n<div id=\"raw\"><script>const mark = \"mark <!-- Hello\";</script><p>Hello again</p></div>\n<div id=\"custom\">İx<script-x><b>Hi</b></script-x> <script>1 < 2; \"</scripts>\"</script>there</div>\n")
        .write(
            FILE,
            r##"require "test_helper"

class CountdownsControllerTest < ActionDispatch::IntegrationTest
  test "the time left reads the clock and assert_select reads text across tags" do
    get "/countdown"
    assert_response :success
    assert_select "#left", /Closes in 3 days left today/
    # Nokogiri's text: no comment, no attribute value, a decoded `<`.
    assert_select "#hidden", /BeforeAfter, xy: 2 < 3/
    # A raw-text element keeps a `<!--` as text, and the text after it.
    assert_select "#raw", /mark <!-- Hello";Hello again/
    # A custom element named like one is not raw text; an end tag is matched
    # whole (`</scripts` ends nothing), and offsets survive non-ASCII text.
    assert_select "#custom", /İxHi 1 < 2; "<\/scripts>"there/
  end

  test "a String params body posted form-urlencoded is parsed into params" do
    assert_difference("Article.count", 1) do
      post articles_url, params: URI.encode_www_form([["article[title]", "Posted"], ["article[body]", "A body long enough"]]),
        headers: { "CONTENT_TYPE" => "application/x-www-form-urlencoded" }
    end
    assert_equal "Posted", Article.last.title
  end
end
"##,
        )
}

#[test]
fn auction_integration_surface_runs() {
    integration().run_test(FILE).assert_passes();
}
