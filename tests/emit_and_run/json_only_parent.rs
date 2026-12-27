//! A controller whose only `show` is JSON, and a subclass that brings an HTML one.

use super::emit_and_run::real_blog;

#[test]
fn a_parent_with_a_json_template_still_renders_it() {
    let run = real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do",
            "  get \"/reports\", to: \"reports#show\"\n  get \"/fancy_reports\", to: \"fancy_reports#show\"\n  resources :articles do",
        )
        .write(
            "app/controllers/reports_controller.rb",
            "class ReportsController < ApplicationController\n  def show\n    @n = 1\n    pick\n  end\n\n  private\n\n  def pick\n    render :show\n  end\nend\n",
        )
        .write("app/controllers/fancy_reports_controller.rb", "class FancyReportsController < ReportsController\nend\n")
        .write("app/views/reports/show.json.jbuilder", "json.n @n\n")
        .write("app/views/fancy_reports/show.html.erb", "<p>fancy <%= @n %></p>\n")
        .write(
            "test/controllers/reports_controller_test.rb",
            r#"require "test_helper"

class ReportsControllerTest < ActionDispatch::IntegrationTest
  test "the parent answers its JSON" do
    get "/reports.json"
    assert_response :success
    assert_equal({ "n" => 1 }, JSON.parse(response.body))
  end
end
"#,
        )
        .run_test("test/controllers/reports_controller_test.rb");
    run.assert_passes();
}
