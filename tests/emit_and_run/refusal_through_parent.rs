//! A `before_action` that says no through a method of a parent controller,
//! or a public one no route reaches, halts the chain as one that renders by
//! itself does; so do a block that says no through a method of its own
//! controller and a filter whose `super` says no. The action ran anyway,
//! after the answer had been sent. The tests pass unchanged in the generated blog
//! on Rails 8.1 (`bin/rails test`).

use super::emit_and_run;

const FILE: &str = "test/controllers/renamings_controller_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  patch \"/renaming\", to: \"renamings#update\"\n  patch \"/recaption\", to: \"recaptions#update\"\n",
        )
        .write(
            "app/controllers/office_controller.rb",
            r#"class OfficeController < ApplicationController
  private

  def turn_away
    head :not_found
  end

  def only_when_paid
    head :payment_required if params[:unpaid]
  end
end
"#,
        )
        .write(
            "app/controllers/renamings_controller.rb",
            r#"class RenamingsController < OfficeController
  before_action :only_by_editors, :only_while_open, :only_when_paid

  def close_up
    head :gone
  end

  def update
    Article.order(:id).first.update!(title: "Renamed")
    render plain: "renamed"
  end

  private

  def only_by_editors
    turn_away unless params[:as] == "editor"
  end

  def only_while_open
    close_up if params[:closed]
  end

  def only_when_paid
    super
  end
end
"#,
        )
        .write(
            "app/controllers/recaptions_controller.rb",
            r#"class RecaptionsController < ApplicationController
  before_action { refuse unless params[:as] == "editor" }

  def update
    Article.order(:id).first.update!(title: "Recaptioned")
    render plain: "recaptioned"
  end

  private

  def refuse
    head :forbidden
  end
end
"#,
        )
        .write(
            FILE,
            r#"require "test_helper"

class RenamingsControllerTest < ActionDispatch::IntegrationTest
  test "a refusal made through the parent's method changes nothing" do
    before = Article.order(:id).first.title
    patch "/renaming"
    assert_response :not_found
    assert_equal before, Article.order(:id).first.title
  end

  test "a refusal made through a public method changes nothing" do
    before = Article.order(:id).first.title
    patch "/renaming", params: { as: "editor", closed: "1" }
    assert_response :gone
    assert_equal before, Article.order(:id).first.title
  end

  test "a refusal made by the parent's method of the same name changes nothing" do
    before = Article.order(:id).first.title
    patch "/renaming", params: { as: "editor", unpaid: "1" }
    assert_response :payment_required
    assert_equal before, Article.order(:id).first.title
  end

  test "a block that refuses through its controller's method changes nothing" do
    before = Article.order(:id).first.title
    patch "/recaption"
    assert_response :forbidden
    assert_equal before, Article.order(:id).first.title
  end

  test "who is let through reaches the action" do
    patch "/renaming", params: { as: "editor" }
    assert_response :success
    assert_equal "Renamed", Article.order(:id).first.title
    patch "/recaption", params: { as: "editor" }
    assert_response :success
    assert_equal "Recaptioned", Article.order(:id).first.title
  end
end
"#,
        )
}

#[test]
fn a_filter_that_refuses_through_another_method_halts() {
    app().run_test(FILE).assert_passes();
}
