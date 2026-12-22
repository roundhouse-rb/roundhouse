//! An `around_action` keeps its place in the controller's chain: a filter
//! registered after it, in the same class or in a child, runs inside its
//! block, and one registered before it runs outside, after filters too. A
//! parent's `around_action :scoped` stands around the record a child's
//! `before_action` looks up. A filter that halts inside it returns to its
//! code after `yield`, and no after filter runs, its parent's neither. An
//! after filter's value is not what the around's `yield` answers. The tests
//! below pass unchanged in the generated blog on Rails 8.1
//! (`bin/rails test`).

use super::emit_and_run;

const FILE: &str = "test/controllers/visits_controller_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/visit\", to: \"visits#show\"\n  get \"/stay\", to: \"stays#show\"\n  get \"/meal\", to: \"meals#show\"\n  get \"/nap\", to: \"naps#show\"\n  get \"/doze\", to: \"dozes#show\"\n  get \"/leaflet\", to: \"leaflets#show\"\n  get \"/poster\", to: \"posters#show\"\n  get \"/catalog\", to: \"catalogs#show\"\n  get \"/ticket\", to: \"tickets#show\"\n  get \"/sheet\", to: \"sheets#show\"\n",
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

  def turn_away = head(:not_found)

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
            "app/controllers/stays_controller.rb",
            r#"class StaysController < GuardedController
  before_action :find_bed

  def show
    @stops << "show"
    render plain: @bed
  end

  private

  def find_bed
    @bed = "bed"
    @stops << @bed
    head :not_found if params[:full]
  end
end
"#,
        )
        .write(
            "app/controllers/meals_controller.rb",
            r#"class MealsController < GuardedController
  around_action :weigh
  before_action :find_table
  after_action :sweep

  def show
    @stops << "show"
    render plain: "served"
  end

  private

  def weigh
    answer = yield
    @stops << (answer == "swept" ? "weighed-after" : "weighed")
  end

  def find_table
    head :not_found if params[:full]
  end

  def sweep
    @stops << "swept"
    "swept"
  end
end
"#,
        )
        .write(
            "app/controllers/naps_controller.rb",
            r#"class NapsController < GuardedController
  before_action :find_pillow

  def show
    @stops << "show"
    render plain: "asleep"
  end

  private

  def find_pillow
    @stops << "pillow"
    turn_away if params[:full]
  end
end
"#,
        )
        .write(
            "app/controllers/dozes_controller.rb",
            r#"class DozesController < GuardedController
  before_action :find_chair

  def show
    @stops << "show"
    render plain: "dozing"
  end

  private

  def find_chair
    turn_away if params[:full]
  end

  def turn_away
    @stops << "sorry"
    super
  end
end
"#,
        )
        .write(
            "app/controllers/leaflets_controller.rb",
            r#"class LeafletsController < GuardedController
  before_action :count_copies
  before_action :answer_from_the_cache

  def show
    @stops << "show"
    render plain: "a leaflet"
  end

  private

  def count_copies
    head :not_found if params[:full]
  end

  def answer_from_the_cache
    fresh_when etag: "first print", template: false
  end
end
"#,
        )
        .write(
            "app/controllers/posters_controller.rb",
            r#"class PostersController < GuardedController
  def show
    fresh_when etag: "second print", template: false
    @stops << "asked"
    return if params[:short]
    @stops << "long"
  end
end
"#,
        )
        .write("app/views/posters/show.html.erb", "<p id=\"poster\"><%= @stops.last %></p>\n")
        .write(
            "app/controllers/catalogs_controller.rb",
            r#"class CatalogsController < ApplicationController
  before_action :answer_from_the_cache

  def show
    @line = "short"
    return if params[:short]
    @line = "long"
  end

  private

  def answer_from_the_cache
    fresh_when etag: "third print", template: false
  end
end
"#,
        )
        .write(
            "app/controllers/sheets_controller.rb",
            "class SheetsController < ApplicationController\n  def show\n    fresh_when etag: \"v\", template: false\n    return\n  end\nend\n",
        )
        .write("app/views/sheets/show.html.erb", "<p id=\"sheet\">a sheet</p>\n")
        .write("app/views/catalogs/show.html.erb", "<p id=\"catalog\"><%= @line %></p>\n")
        .write(
            "app/controllers/tickets_controller.rb",
            r#"class TicketsController < GuardedController
  before_action :new

  def show
    @stops << "show"
    render plain: "a ticket"
  end

  private

  def new
    @stops << "new"
    head :not_found if params[:full]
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

  test "a before_action that halts runs no after_action of a parent" do
    get "/stay"
    assert_response :success
    assert_equal "arrive timed-in bed show timed-out scoped-out reported", response.headers["X-Stops"]
    get "/stay", params: { full: "1" }
    assert_response :not_found
    assert_equal "arrive timed-in bed timed-out scoped-out", response.headers["X-Stops"]
  end

  test "nor one that answers through a method of the parent" do
    get "/nap"
    assert_response :success
    assert_equal "arrive timed-in pillow show timed-out scoped-out reported", response.headers["X-Stops"]
    get "/nap", params: { full: "1" }
    assert_response :not_found
    assert_equal "arrive timed-in pillow timed-out scoped-out", response.headers["X-Stops"]
  end

  test "nor one that answers through its own method's super" do
    get "/doze", params: { full: "1" }
    assert_response :not_found
    assert_equal "arrive timed-in sorry timed-out scoped-out", response.headers["X-Stops"]
  end

  test "nor one that answers 304" do
    get "/leaflet"
    assert_response :success
    assert_equal "a leaflet", response.body
    get "/leaflet", headers: { "If-None-Match" => response.headers["ETag"] }
    assert_response :not_modified
    assert_equal "arrive timed-in timed-out scoped-out", response.headers["X-Stops"]
  end

  test "an action that asks for a conditional GET renders its template unless that is 304" do
    get "/poster"
    assert_response :success
    assert_select "p#poster", "long"
    get "/poster", params: { short: "1" }
    assert_response :success
    assert_select "p#poster", "asked"
    get "/poster", params: { short: "1" }, headers: { "If-None-Match" => response.headers["ETag"] }
    assert_response :not_modified
    assert_equal "", response.body
  end

  test "so does one that ends in a return" do
    get "/sheet"
    assert_response :success
    assert_select "p#sheet", "a sheet"
    get "/sheet", headers: { "If-None-Match" => response.headers["ETag"] }
    assert_response :not_modified
    assert_equal "", response.body
  end

  test "so does one behind a filter that asks" do
    get "/catalog"
    assert_select "p#catalog", "long"
    get "/catalog", params: { short: "1" }
    assert_response :success
    assert_select "p#catalog", "short"
    get "/catalog", params: { short: "1" }, headers: { "If-None-Match" => response.headers["ETag"] }
    assert_response :not_modified
    assert_equal "", response.body
  end

  test "a before_action may be called new" do
    get "/ticket"
    assert_response :success
    assert_equal "arrive timed-in new show timed-out scoped-out reported", response.headers["X-Stops"]
    get "/ticket", params: { full: "1" }
    assert_response :not_found
    assert_equal "arrive timed-in new timed-out scoped-out", response.headers["X-Stops"]
  end

  test "an around_action does not read what an after_action answered" do
    get "/meal"
    assert_response :success
    assert_equal "arrive timed-in show swept weighed timed-out scoped-out reported", response.headers["X-Stops"]
    get "/meal", params: { full: "1" }
    assert_response :not_found
    assert_equal "arrive timed-in weighed timed-out scoped-out", response.headers["X-Stops"]
  end
end
"#,
        )
}

#[test]
fn filters_run_inside_the_around_actions_registered_before_them() {
    app().run_test(FILE).assert_passes();
}

/// A filter that stays a call leaves `def show; end` with no read of `@article` but the template's argument, and
/// that has the type the template declares: Crystal refuses the `Article?` of the ivar there.
#[test]
fn what_only_the_template_reads_keeps_its_type_behind_a_filter_that_stays_a_call() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n",
            "class ApplicationController < ActionController::Base\n  after_action :count_visit\n\n  def count_visit\n    @visits = 1\n  end\n",
        )
        .edit(
            "app/controllers/articles_controller.rb",
            "      @article = Article.find(params.expect(:id))\n",
            "      @article = Article.find(params.expect(:id))\n      head :forbidden if @article.title == \"Secret\"\n",
        )
        .emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    let controller = std::fs::read_to_string(emitted.join("src/controllers/articles_controller.cr")).unwrap();
    assert!(controller.contains("set_article if [:show, :edit, :update, :destroy].includes?(action_name)"), "{controller}");
    for view in ["show", "edit"] {
        assert!(controller.contains(&format!("Views::Articles.{view}(@article.not_nil!, ")), "{view}:\n{controller}");
    }
}
