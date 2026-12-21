//! An `around_action` keeps its place in the controller's chain: a filter
//! registered after it, in the same class or in a child, runs inside its
//! block, and one registered before it runs outside, after filters too. A
//! parent's `around_action :scoped` stands around the record a child's
//! `before_action` looks up. A filter that halts inside it returns to its
//! code after `yield`, and no after filter runs. The test below passes unchanged in the generated
//! blog on Rails 8.1 (`bin/rails test`).

use super::emit_and_run;

const FILE: &str = "test/controllers/visits_controller_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/visit\", to: \"visits#show\"\n",
        )
        .write(
            "app/controllers/guarded_controller.rb",
            r#"class GuardedController < ApplicationController
  before_action :arrive
  after_action :report
  around_action :scoped, if: -> { params[:open].blank? }
  around_action :timed

  private

  def arrive
    @stops = [ "arrive" ]
  end

  def report
    @stops << "reported"
    response.headers["X-Stops"] = @stops.join(" ")
  end

  def scoped
    @scoped = true
    yield
    @scoped = false
    @stops << "scoped-out"
    response.headers["X-Stops"] = @stops.join(" ")
  end

  def timed
    @stops << "timed-in"
    yield
    @stops << "timed-out"
  end
end
"#,
        )
        .write(
            "app/controllers/visits_controller.rb",
            r#"class VisitsController < GuardedController
  before_action :find_room
  around_action :lights
  after_action :sweep

  def show
    @stops << "show"
    render plain: @stops.join(" ")
  end

  private

  def find_room
    @stops << (@scoped ? "room-scoped" : "room-open")
    head :not_found if params[:full]
  end

  def sweep
    @stops << "swept"
  end

  def lights
    @stops << "lights-on"
    yield
    @stops << "lights-off"
  end
end
"#,
        )
        .write(
            FILE,
            r#"require "test_helper"

class VisitsControllerTest < ActionDispatch::IntegrationTest
  test "a child's before_action runs inside its parent's around_action" do
    get "/visit"
    assert_response :success
    assert_equal "arrive timed-in room-scoped lights-on show", response.body
    assert_equal "arrive timed-in room-scoped lights-on show swept lights-off timed-out scoped-out reported", response.headers["X-Stops"]
  end

  test "an around_action whose condition fails leaves the rest of the chain" do
    get "/visit", params: { open: "1" }
    assert_response :success
    assert_equal "arrive timed-in room-open lights-on show swept lights-off timed-out reported", response.headers["X-Stops"]
  end

  test "a halted chain returns to the around_action and runs no after_action" do
    get "/visit", params: { full: "1" }
    assert_response :not_found
    assert_equal "arrive timed-in room-scoped timed-out scoped-out", response.headers["X-Stops"]
  end
end
"#,
        )
}

#[test]
fn filters_run_inside_the_around_actions_registered_before_them() {
    app().run_test(FILE).assert_passes();
}
