//! Methods a template defines for itself, against what Rails 8.1.4 renders of it (`view_defs/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub const TEMPLATE: &str = include_str!("view_defs/index.html.erb");

pub fn app(template: &str) -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/names\", to: \"names#index\"\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/names_controller.rb", "class NamesController < ApplicationController\n  def index\n    @names = %w[ann <bo> cy di]\n  end\nend\n")
        .write("app/views/names/index.html.erb", template)
}

pub const TEST: &str = "test/controllers/names_controller_test.rb";

/// The template's app with a test that asks for the page.
pub fn tested() -> Overlay {
    app(TEMPLATE)
        .write("test/test_helper.rb", "ENV[\"RAILS_ENV\"] ||= \"test\"\nrequire_relative \"../config/environment\"\nrequire \"rails/test_help\"\n")
        .write(
            TEST,
            &format!(
                r##"require "test_helper"

class NamesControllerTest < ActionDispatch::IntegrationTest
  test "the page is the one Rails renders" do
    get "/names"
    assert_response :success
    assert_equal {:?}, response.body.gsub(/\n+/, "\n")
  end
end
"##,
                include_str!("view_defs/rails.html")
            ),
        )
}
