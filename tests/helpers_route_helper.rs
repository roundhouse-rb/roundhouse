//! `helpers.<route helper>` answers from the view context, as Rails' proxy does for a route helper. It went to
//! `ActionView::ViewHelpers`, which has no `articles_path`, unless an app helper module owned the name.
//! (A component's `helpers.images_path` is the same call; a controller's is what the blog can run here.)

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn helpers_reaches_a_route_helper_from_an_action() {
    emit_and_run::real_blog()
        .write(
            "app/controllers/probes_controller.rb",
            "class ProbesController < ApplicationController\n  def show\n    render plain: [helpers.articles_path, helpers.article_path(1)].join(\" \")\n  end\nend\n",
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"probes/show\", to: \"probes#show\", as: :probe\n",
        )
        .write(
            "test/controllers/probes_controller_test.rb",
            r##"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "helpers.articles_path is the route helper" do
    get "/probes/show"
    assert_response :success
    assert_equal "/articles /articles/1", response.body
  end
end
"##,
        )
        .run_test("test/controllers/probes_controller_test.rb")
        .assert_passes();
}
