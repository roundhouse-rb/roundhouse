//! `response.body = ...` replaces what the action rendered, as
//! ActionDispatch::Response#body= does: an around_action rewrites the
//! rendered JSON after `yield`, and the status and content type the action
//! set stay. 
//! The test
//! passes unchanged in the generated blog on Rails 8.1.4 (`bin/rails test`).

use super::emit_and_run;

pub const FILE: &str = "test/controllers/ledgers_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  resources :ledgers, only: :show\n",
        )
        .write(
            "app/controllers/ledgers_controller.rb",
            r#"class LedgersController < ApplicationController
  around_action :strip_private_fields

  def show
    render json: { "id" => params[:id].to_i, "balance" => 40, "pin" => "1234" }, status: :accepted
  end

  private

  def strip_private_fields
    yield
    payload = JSON.parse(response.body)
    payload.delete("pin")
    response.body = JSON.generate(payload)
  end
end
"#,
        )
        .write(
            FILE,
            r#"require "test_helper"

class LedgersControllerTest < ActionDispatch::IntegrationTest
  test "body= replaces the rendered body" do
    get ledger_url(3)
    assert_response :accepted
    assert_equal "application/json", response.media_type
    assert_equal({ "id" => 3, "balance" => 40 }, JSON.parse(response.body))
    assert_not_includes response.body, "1234"
  end
end
"#,
        )
}
