//! What a request that fails the forgery check gets, by the strategy and by an app's own `handle_unverified_request`
//! (discourse's), as Rails 8.1.4 answers.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/guards_controller_test.rb";

fn controller(name: &str, declared: &str, own: &str) -> String {
    format!(
        "class {name}Controller < ApplicationController\n  protect_from_forgery{declared}\n\n  def login\n    session[:user] = \"ann\"\n    head :ok\n  end\n\n  def create\n    render plain: \"made #{{session[:user].inspect}}\"\n  end\n{own}end\n"
    )
}

pub fn app() -> emit_and_run::Overlay {
    let mut routes = String::from("  root \"articles#index\"\n");
    for name in ["nulled", "emptied", "raised", "answered"] {
        routes.push_str(&format!("  post \"/{name}/login\", to: \"{name}#login\"\n  post \"/{name}/create\", to: \"{name}#create\"\n"));
    }
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &routes)
        .write("app/controllers/nulled_controller.rb", &controller("Nulled", " with: :null_session, except: :login", ""))
        .write("app/controllers/emptied_controller.rb", &controller("Emptied", " with: :reset_session, except: :login", ""))
        .write("app/controllers/raised_controller.rb", &controller("Raised", " with: :exception, except: :login", ""))
        .write(
            "app/controllers/answered_controller.rb",
            &controller(
                "Answered",
                " except: :login",
                "\n  private\n\n  def handle_unverified_request\n    unless params[:key] == \"k\"\n      super\n      render plain: \"bad token #{session[:user].inspect}\", status: :forbidden\n    end\n  end\n",
            ),
        )
        .write(
            TEST,
            r##"require "test_helper"

class GuardsControllerTest < ActionDispatch::IntegrationTest
  setup { ActionController::Base.allow_forgery_protection = true }
  teardown { ActionController::Base.allow_forgery_protection = false }

  test "each strategy" do
    post "/nulled/login"
    post "/nulled/create"
    assert_response :success
    assert_equal "made nil", response.body
    post "/emptied/login"
    post "/emptied/create"
    assert_response :success
    assert_equal "made nil", response.body
    post "/raised/create"
    assert_response 422
  end

  test "the app's own answer" do
    post "/answered/login"
    post "/answered/create"
    assert_response :forbidden
    assert_equal "bad token nil", response.body
    post "/answered/create", params: { key: "k" }
    assert_response :success
    assert_equal "made \"ann\"", response.body
  end
end
"##,
        )
}
