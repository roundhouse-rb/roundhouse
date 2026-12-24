//! The Ruby half of `support/rails_nilable_receivers_app.rs`, and a request parameter read as a day.

use super::rails_nilable_receivers_app::{SCRIPT, app};

#[test]
fn a_nilable_value_answers_as_rails_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("nilable receivers passed"), "{}", run.stdout);
}

/// CRuby's own `Numeric#to_fs` would answer for a call the lowering missed.
#[test]
fn a_nilable_numbers_to_fs_is_lowered() {
    let (tree, errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let figure = std::fs::read_to_string(tree.join("app/models/figure.rb")).unwrap();
    assert!(!figure.contains(".to_fs(") && figure.contains("ActiveSupport.value_to_date("), "{figure}");
}

/// A String the analysis did not type reaches CRuby's own `to_date`.
#[test]
fn a_string_of_no_known_type_is_read_as_a_day() {
    super::emit_and_run::real_blog()
        .write("app/models/figure.rb", "class Figure\n  def self.day(text)\n    text.to_date\n  end\nend\n")
        .run_ruby("raise Figure.day(\"2020-02-29\").to_s unless Figure.day(\"2020-02-29\").to_s == \"2020-02-29\" && Figure.day(\" \").nil?\n")
        .assert_passes();
}

#[test]
fn a_request_parameter_is_read_as_a_day() {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/day\" => \"days#show\"\n")
        .write(
            "app/controllers/days_controller.rb",
            r#"class DaysController < ApplicationController
  def show
    from = params[:from]&.to_date || Date.new(2000, 1, 1)
    till = params[:till].present? ? params[:till].to_date.end_of_month : nil
    at = params[:q] ? Date.parse(params[:q][:at]) : nil
    render plain: [from, till, at].map(&:to_s).join(",")
  end
end
"#,
        )
        .write(
            "test/controllers/days_controller_test.rb",
            r#"require "test_helper"

class DaysControllerTest < ActionDispatch::IntegrationTest
  test "days" do
    get "/day"
    assert_equal "2000-01-01,,", response.body
    get "/day", params: { from: "2020-02-03", till: "2020-02-03", q: { at: "2021-05-06" } }
    assert_equal "2020-02-03,2020-02-29,2021-05-06", response.body
    get "/day", params: { from: "" }
    assert_equal "2000-01-01,,", response.body
  end
end
"#,
        )
        .run_test("test/controllers/days_controller_test.rb")
        .assert_passes();
}

/// The app's own `String#to_date` answers, not Rails'.
#[test]
fn an_apps_own_to_date_is_not_replaced() {
    super::emit_and_run::real_blog()
        .write("lib/string_day.rb", "class String\n  def to_date\n    Date.new(2000, 1, 1)\n  end\nend\n")
        .write("config/initializers/string_day.rb", "require Rails.root.join(\"lib/string_day\").to_s\n")
        .write("app/models/figure.rb", "class Figure\n  def self.day(text)\n    \"#{text}\".to_date\n  end\nend\n")
        .run_ruby("raise Figure.day(\"special\").to_s unless Figure.day(\"special\").to_s == \"2000-01-01\"\n")
        .assert_passes();
}

#[test]
fn a_blank_string_of_another_encoding_is_no_day() {
    super::emit_and_run::real_blog()
        .write("app/models/figure.rb", "class Figure\n  def self.day\n    \" \".encode(\"UTF-16LE\").to_date\n  end\nend\n")
        .run_ruby("raise Figure.day.inspect unless Figure.day.nil?\n")
        .assert_passes();
}

/// No strict runtime carries the Date package: the target refuses the app as a whole.
#[test]
#[should_panic(expected = "Date-only values are not supported")]
fn a_strict_target_refuses_a_string_read_as_a_day() {
    super::emit_and_run::real_blog()
        .write("app/models/figure.rb", "class Figure\n  def self.day(text)\n    \"#{text}\".to_date.to_s\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Rust);
}
