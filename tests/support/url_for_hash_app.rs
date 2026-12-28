//! `url_for` of a Hash only the run knows, in a view, a helper and a controller, as Rails 8.1.4 answers: `TEST` passes
//! unchanged in the same app under Rails.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/searches_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/search/:section\", to: \"searches#index\"\n  get \"/away\", to: \"searches#away\"\n",
        )
        .write(
            "app/controllers/searches_controller.rb",
            r##"class SearchesController < ApplicationController
  helper_method :pagination_params

  def index
  end

  def away
    redirect_to url_for(params.to_unsafe_h.merge(action: "index", section: "all"))
  end

  private

  def pagination_params
    params.permit(:q)
  end
end
"##,
        )
        .write(
            "app/helpers/searches_helper.rb",
            "module SearchesHelper\n  def previous_page\n    url_for(request.query_parameters.merge(page: 1).except(\"extra\"))\n  end\nend\n",
        )
        .write(
            "app/views/searches/index.html.erb",
            "<a class=\"next\" href=\"<%= url_for(pagination_params.merge(page: 2)) %>\">next</a>\n<a class=\"previous\" href=\"<%= previous_page %>\">previous</a>\n<a class=\"plain\" href=\"<%= url_for(\"/plain?a=1\") %>\">plain</a>\n",
        )
        .write(
            TEST,
            r##"require "test_helper"

class SearchesControllerTest < ActionDispatch::IntegrationTest
  test "a page's links" do
    get "/search/posts", params: { q: "a b", extra: "x" }
    assert_response :success
    assert_includes response.body, "<a class=\"next\" href=\"/search/posts?page=2&amp;q=a+b\">"
    assert_includes response.body, "<a class=\"previous\" href=\"/search/posts?page=1&amp;q=a+b\">"
    assert_includes response.body, "<a class=\"plain\" href=\"/plain?a=1\">"
  end

  test "a redirect" do
    get "/away", params: { q: "z" }
    assert_redirected_to "http://www.example.com/search/all?q=z"
  end
end
"##,
        )
}
