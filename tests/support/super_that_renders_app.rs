//! An action whose `super` answers, and one whose `super` leaves the answer to it, as Rails 8.1.4 answers: `TEST` passes
//! unchanged in the same app under Rails.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/child_pages_controller_test.rb";

const FILES: &[(&str, &str)] = &[
    (
        "app/controllers/parent_pages_controller.rb",
        r##"class ParentPagesController < ApplicationController
  def answered
    render plain: "parent #{@who}"
  end

  def moved
    redirect_to "/articles"
  end

  def loaded
    @who = "loaded by the parent"
  end

  def maybe
    render plain: "early" if params[:early]
  end

  def blocked
    @who = "blocked"
    yield if block_given?
  end
end
"##,
    ),
    (
        "app/controllers/child_pages_controller.rb",
        r##"class ChildPagesController < ParentPagesController
  def answered
    @who = "child"
    super
  end

  def moved
    super
    flash[:notice] = "moved"
  end

  def loaded
    super
    @more = "and the child"
  end

  def maybe
    super
  end

  def blocked
    super do
      return render plain: "in the block"
    end
  end
end
"##,
    ),
    ("app/views/child_pages/loaded.html.erb", "<p><%= @who %> <%= @more %></p>\n"),
    ("app/views/child_pages/maybe.html.erb", "<p>late</p>\n"),
    (
        TEST,
        r##"require "test_helper"

class ChildPagesControllerTest < ActionDispatch::IntegrationTest
  test "super answers" do
    get "/child_pages/answered"
    assert_response :success
    assert_equal "parent child", response.body
    get "/child_pages/moved"
    assert_redirected_to "/articles"
    assert_equal "moved", flash[:notice]
    get "/child_pages/maybe", params: { early: "1" }
    assert_equal "early", response.body
    get "/child_pages/blocked"
    assert_equal "in the block", response.body
  end

  test "super leaves the answer to the template" do
    get "/child_pages/loaded"
    assert_response :success
    assert_includes response.body, "<p>loaded by the parent and the child</p>"
    get "/child_pages/maybe"
    assert_includes response.body, "<p>late</p>"
  end
end
"##,
    ),
];

pub fn app() -> emit_and_run::Overlay {
    let app = emit_and_run::real_blog().edit(
        "config/routes.rb",
        "  root \"articles#index\"\n",
        "  root \"articles#index\"\n  get \"/child_pages/answered\", to: \"child_pages#answered\"\n  get \"/child_pages/moved\", to: \"child_pages#moved\"\n  get \"/child_pages/loaded\", to: \"child_pages#loaded\"\n  get \"/child_pages/maybe\", to: \"child_pages#maybe\"\n  get \"/child_pages/blocked\", to: \"child_pages#blocked\"\n",
    );
    FILES.iter().fold(app, |app, (path, text)| app.write(path, text))
}
