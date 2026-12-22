//! `rescue_from` in a concern's `included do` answers for every controller
//! that includes it, as if written there: in its block form, with a
//! handler method (its own, the includer's or one above it, given the
//! exception if it takes one), and for an exception that the concern or
//! the namespace around it defines. The last handler registered goes
//! first: `include A, B` registers B's ahead of A's, in a concern as well,
//! and a subclass that includes the concern once more registers no handler.
//! The tests pass unchanged in the generated blog on Rails 8.1
//! (`bin/rails test`).

use super::emit_and_run;

const FILE: &str = "test/controllers/stamps_controller_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/stamp\", to: \"stamps#show\"\n  get \"/franked\", to: \"franked#show\"\n  get \"/ledger\", to: \"ledgers#show\"\n  get \"/parcel\", to: \"parcels#show\"\n  get \"/counter\", to: \"counters#show\"\n  get \"/letter\", to: \"letters#show\"\n  get \"/postcard\", to: \"postcards#show\"\n  get \"/blot\", to: \"blots#show\"\n  resource :seal, only: [ :show, :edit, :update ]\n",
        )
        .write(
            "app/controllers/concerns/stamped.rb",
            r#"module Stamped
  extend ActiveSupport::Concern

  class Smudged < StandardError; end

  module Errors
    class Folded < StandardError; end
  end

  included do
    rescue_from(Smudged) { |error| render plain: "smudged by #{error.message}", status: :conflict }
    rescue_from Errors::Folded, ArgumentError, with: :unreadable
    rescue_from(FloatDomainError) { render plain: "stamped: domain", status: :bad_request }
  end

  private

  def unreadable(error)
    render plain: "unreadable: #{error.message}", status: :bad_request
  end
end
"#,
        )
        .edit(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n",
            "class ApplicationController < ActionController::Base\n  def overdue(error) = render(plain: \"overdue: #{error.message}\", status: :gone)\n  private :overdue\n\n",
        )
        .write("app/models/postal/torn.rb", "class Postal::Torn < StandardError\nend\n")
        .write(
            "app/controllers/concerns/postal/sorted.rb",
            r#"module Postal
  module Sorted
    extend ActiveSupport::Concern

    included do
      rescue_from(Torn) { |error| render plain: "sorted: #{error.message}", status: :conflict }
      rescue_from KeyError, with: :overdue
      rescue_from(IOError) { render plain: "sorted io", status: :conflict }
    end
  end
end
"#,
        )
        .write(
            "app/controllers/concerns/weighed.rb",
            r#"module Weighed
  extend ActiveSupport::Concern

  included do
    rescue_from(IOError) { render plain: "weighed io", status: :conflict }
  end
end
"#,
        )
        .write(
            "app/controllers/concerns/tracked.rb",
            r#"module Tracked
  extend ActiveSupport::Concern
  include Weighed, Delayed

  included do
    before_action { stops << "tracked" }
    rescue_from KeyError, with: :not_tracked
  end

  private

  def stops = @stops ||= []
  def not_tracked(error) = render(plain: "not tracked: #{error.message}", status: :not_found)
end
"#,
        )
        .write(
            "app/controllers/concerns/delayed.rb",
            r#"module Delayed
  extend ActiveSupport::Concern

  included do
    before_action { stops << "delayed" }
    rescue_from(StandardError) { render plain: "delayed", status: :service_unavailable }
  end
end
"#,
        )
        .write(
            "app/controllers/parcels_controller.rb",
            r#"class ParcelsController < ApplicationController
  include Tracked

  def show
    raise IOError, "closed" if params[:closed]
    raise KeyError, "P-1" if params[:lost]
    render plain: stops.join(" ")
  end
end
"#,
        )
        .write(
            "app/controllers/ledgers_controller.rb",
            r#"class LedgersController < ApplicationController
  include Weighed, Postal::Sorted

  def show
    raise Postal::Torn, "page" if params[:torn]
    raise KeyError, "since May" if params[:late]
    raise IOError, "closed" if params[:closed]
    render plain: "ledger"
  end
end
"#,
        )
        .write(
            "app/controllers/franked_controller.rb",
            r#"class FrankedController < StampsController
  include Stamped

  private

  def unreadable
    render plain: "franked: unreadable", status: :bad_request
  end
end
"#,
        )
        .write(
            "app/controllers/letters_controller.rb",
            r#"class LettersController < StampsController
  private

  def smeared = render(plain: "letter: smeared", status: :bad_request)
  alias_method :unreadable, :smeared
end
"#,
        )
        .write(
            "app/controllers/concerns/faded.rb",
            "module Faded\n  extend ActiveSupport::Concern\n\n  private\n\n  def faded = render(plain: \"faded\", status: :gone)\nend\n",
        )
        .write(
            "app/controllers/postcards_controller.rb",
            r#"class PostcardsController < StampsController
  rescue_from IndexError, with: :washed_out
  rescue_from KeyError, with: :overdue
  include Faded

  private

  def unreadable(error = nil)
    render plain: "postcard: #{error&.message || "unread"}", status: :bad_request
  end

  def overdue(...) = super
  alias_method :washed_out, :faded
end
"#,
        )
        .write(
            "app/controllers/seals_controller.rb",
            r#"class SealsController < ApplicationController
  include Weighed
  before_action :broken, only: :edit
  before_action :molten, only: :update
  rescue_from EncodingError, with: :broken
  rescue_from IndexError, with: :too_warm

  def show = raise(params[:warm] ? IndexError : EncodingError, "wax")
  def edit = render(plain: "a whole seal")
  def update = render(plain: "a new seal")

  private

  def broken = render(plain: "seal broken", status: :gone)
  def molten = render(plain: "seal molten", status: :locked)
  alias_method :too_warm, :molten
end
"#,
        )
        .write(
            "app/controllers/blots_controller.rb",
            r#"class BlotsController < ApplicationController
  rescue_from RangeError, with: :blotted

  def show = raise(RangeError, "wet ink")

  private

  def blotted(error = nil) = render(plain: "blotted: #{error&.message || "dry"}", status: :conflict)
end
"#,
        )
        .write("lib/counter_base.rb", "class CounterBase < StampsController\nend\n")
        .write(
            "app/controllers/counters_controller.rb",
            r#"class CountersController < CounterBase
  include Stamped

  def show = raise(Stamped::Smudged, "a counter")
end
"#,
        )
        .write(
            "app/controllers/stamps_controller.rb",
            r#"class StampsController < ApplicationController
  include Stamped
  rescue_from(RangeError) { render plain: "out of range", status: :bad_request }

  def show
    raise FloatDomainError, "far" if params[:far]
    raise Smudged, "ink" if params[:ink]
    raise ArgumentError, "torn" if params[:torn]
    raise Errors::Folded, "twice" if params[:folded]
    raise KeyError, "a postcard" if params[:late]
    raise IndexError, "1912" if params[:old]
    render plain: "stamped"
  end
end
"#,
        )
        .write(
            FILE,
            r#"require "test_helper"

class StampsControllerTest < ActionDispatch::IntegrationTest
  test "what nothing raises is answered by the action" do
    get "/stamp"
    assert_response :success
    assert_equal "stamped", response.body
  end

  test "an exception of the concern's own is answered by its block" do
    get "/stamp", params: { ink: "1" }
    assert_response :conflict
    assert_equal "smudged by ink", response.body
  end

  test "and one by the method it names" do
    get "/stamp", params: { torn: "1" }
    assert_response :bad_request
    assert_equal "unreadable: torn", response.body
    get "/stamp", params: { folded: "1" }
    assert_equal "unreadable: twice", response.body
  end

  test "one the concern's namespace defines is found from another" do
    get "/ledger", params: { torn: "1" }
    assert_response :conflict
    assert_equal "sorted: page", response.body
  end

  test "a handler method above the includer is given the exception" do
    get "/ledger", params: { late: "1" }
    assert_response :gone
    assert_equal "overdue: since May", response.body
  end

  test "of two concerns in one include the first one's handler wins" do
    get "/ledger", params: { closed: "1" }
    assert_equal "weighed io", response.body
  end

  test "nor does it matter that the two are included by a concern" do
    get "/parcel", params: { closed: "1" }
    assert_response :conflict
    assert_equal "weighed io", response.body
    get "/parcel"
    assert_equal "delayed tracked", response.body
  end

  test "a concern that includes others has a handler method of its own" do
    get "/parcel", params: { lost: "1" }
    assert_response :not_found
    assert_equal "not tracked: P-1", response.body
  end

  test "a subclass that includes it again registers no handler anew" do
    get "/franked", params: { far: "1" }
    assert_equal "out of range", response.body
  end

  test "and its own method answers without the exception it does not take" do
    get "/franked", params: { torn: "1" }
    assert_response :bad_request
    assert_equal "franked: unreadable", response.body
  end

  test "so does one it names by an alias" do
    get "/letter", params: { torn: "1" }
    assert_response :bad_request
    assert_equal "letter: smeared", response.body
  end

  test "a method that is a filter as well is there for the handler" do
    get "/seal/edit"
    assert_equal "seal broken", response.body
    get "/seal"
    assert_response :gone
    assert_equal "seal broken", response.body
  end

  test "and so where the handler names an alias of it" do
    patch "/seal"
    assert_equal "seal molten", response.body
    get "/seal", params: { warm: "1" }
    assert_response :locked
    assert_equal "seal molten", response.body
  end

  test "a subclass's own method may leave the exception optional" do
    get "/postcard", params: { torn: "1" }
    assert_response :bad_request
    assert_equal "postcard: torn", response.body
    get "/postcard", params: { late: "1" }
    assert_equal "overdue: a postcard", response.body
  end

  test "a handler that takes the exception optionally is given it" do
    get "/blot"
    assert_response :conflict
    assert_equal "blotted: wet ink", response.body
  end

  test "an alias may be of a concern's method" do
    get "/postcard", params: { old: "1" }
    assert_response :gone
    assert_equal "faded", response.body
  end

  test "it is answered past a superclass that is no controller of app/" do
    get "/counter"
    assert_response :conflict
    assert_equal "smudged by a counter", response.body
  end
end
"#,
        )
}

#[test]
fn a_concerns_rescue_from_answers_for_its_includers() {
    app().run_test(FILE).assert_passes();
}

/// A `rescue_from` that is not read calls nothing, so it keeps no filter's method either: on Go, C# and Rust one that
/// redirects does not compile by itself.
#[test]
fn a_handler_that_is_not_read_keeps_no_method() {
    let (emitted, _) = emit_and_run::real_blog()
        .edit("config/routes.rb", "Rails.application.routes.draw do\n", "Rails.application.routes.draw do\n  resource :seal, only: %i[show edit]\n")
        .write(
            "app/controllers/seals_controller.rb",
            r#"class SealsController < ApplicationController
  before_action :broken, only: :edit
  rescue_from "KeyError", with: :broken

  def show = head(:ok)
  def edit = head(:ok)

  private

  def broken = redirect_to(articles_path, alert: "The seal is broken")
end
"#,
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let controller = std::fs::read_to_string(emitted.join("app/controllers/seals_controller.rb")).unwrap();
    assert!(controller.contains("The seal is broken") && !controller.contains("def broken"), "{controller}");
}

/// An `attr_reader` of the handler's name is a method of no parameters, which
/// Rails calls bare: the exception does not go to a method above it.
#[test]
fn a_reader_of_the_handlers_name_is_called_bare() {
    let (emitted, _) = emit_and_run::real_blog()
        .write(
            "app/controllers/concerns/scuffed.rb",
            "module Scuffed\n  extend ActiveSupport::Concern\n\n  private\n\n  def scuffed(error) = render(plain: error.message)\nend\n",
        )
        .edit(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n",
            "class ApplicationController < ActionController::Base\n  include Scuffed\n",
        )
        .edit(
            "app/controllers/articles_controller.rb",
            "class ArticlesController < ApplicationController\n",
            "class ArticlesController < ApplicationController\n  attr_reader :scuffed\n  rescue_from KeyError, with: :scuffed\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let controller = std::fs::read_to_string(emitted.join("app/controllers/articles_controller.rb")).unwrap();
    assert!(controller.contains("scuffed") && !controller.contains("scuffed(__rescued)"), "{controller}");
}
