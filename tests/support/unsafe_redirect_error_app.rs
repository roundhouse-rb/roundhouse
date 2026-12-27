//! What `redirect_to` refuses, and the class a controller rescues it by (discourse's `ListController`), as Rails 8.1.4 with
//! `load_defaults 8.1` answers: `TEST` passes unchanged in the same app under Rails.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/leaves_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/leave/:how\", to: \"leaves#show\"\n",
        )
        .write(
            "app/controllers/leaves_controller.rb",
            r##"class LeavesController < ApplicationController
  rescue_from ActionController::Redirecting::UnsafeRedirectError do |e|
    render plain: "refused: #{e.message[0, 35]}", status: :unprocessable_content
  end

  def show
    case params[:how]
    when "other" then redirect_to "https://evil.test/"
    when "allowed" then redirect_to "https://evil.test/", allow_other_host: true
    when "query" then redirect_to "?page=2"
    when "control" then redirect_to "https://evil.test/\b", allow_other_host: true
    when "break" then redirect_to "/a\r\nb"
    else raise ArgumentError, "not a redirect"
    end
  rescue ArgumentError => e
    render plain: e.message
  end
end
"##,
        )
        .write(
            TEST,
            r##"require "test_helper"

class LeavesControllerTest < ActionDispatch::IntegrationTest
  test "a refused redirect is Rails' own error" do
    get "/leave/other"
    assert_response :unprocessable_content
    assert_equal "refused: Unsafe redirect to \"https://evil.te", response.body
    get "/leave/control"
    assert_response :unprocessable_content
    assert_equal "refused: The redirect URL https://evil.test/", response.body
    get "/leave/raise"
    assert_equal "not a redirect", response.body
  end

  test "what goes through" do
    get "/leave/allowed"
    assert_equal "https://evil.test/", response.location
    get "/leave/query"
    assert_equal "http://www.example.com?page=2", response.location
    get "/leave/break"
    assert_equal "http://www.example.com/ab", response.location
  end
end
"##,
        )
}
