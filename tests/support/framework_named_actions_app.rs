//! Actions, helpers and ivars named as the runtime's controller names its own state, and what Rails 8.1.4 answers there:
//! `TEST` passes unchanged in the same app under Rails.

use super::emit_and_run;

pub const TEST_PATH: &str = "test/controllers/things_controller_test.rb";

const FILES: &[(&str, &str)] = &[
    (
        "app/controllers/concerns/logs_in.rb",
        r##"module LogsIn
  extend ActiveSupport::Concern
  included do
    before_action :track, only: :tracked
    rescue_from(ArgumentError) { |e| @session = e.message; render plain: "rescued #{@session} #{session[:n].inspect}" }
  end
  def track
    @session = "tracked"
  end
end
"##,
    ),
    (
        "app/controllers/things_controller.rb",
        r##"class ThingsController < ApplicationController
  before_action :notice_given, only: :notice

  def status
    render json: { open: true, at: action_name }, status: :accepted
  end

  def notice
    render plain: "a notice, #{@given}"
  end

  def location
    redirect_to "/things/notice"
  end

  def headers
    @location = "Kyoto"
  end

  def other
    render plain: body
  end

  private

  def body
    return @body if defined?(@body)

    @body = "from the app"
  end

  def notice_given
    @given = "given"
  end

  def alert
    "helped"
  end
  helper_method :alert
end
"##,
    ),
    (
        "app/controllers/sub_things_controller.rb",
        r##"class SubThingsController < ThingsController
  before_action :mark, if: :location, only: :guarded

  def guarded
    render plain: [@marked, method(:body).call, send(:body), labelled].join(",")
  end

  def location
    true
  end

  def show
    render plain: body + "!"
  end

  def helped
  end

  private

  def body
    "sub " + super
  end

  def labelled(text = body)
    text
  end

  def mark
    @marked = "marked"
  end
end
"##,
    ),
    (
        "app/controllers/logins_controller.rb",
        r##"class LoginsController < ApplicationController
  include LogsIn

  def start
    session[:user] = "ann"
    @session = "mine"
    @params = "own"
    session[:token] = @session
    render plain: [@session, @params, params[:q]].join(",")
  end

  def after
    render plain: [session[:user], session[:token]].join(",")
  end

  def shown
    @session = "live"
  end

  def tracked
    session[:n] = "1"
    render plain: [@session, session[:n]].join(",")
  end

  def raised
    raise ArgumentError, "bad"
  end

  def verb
    render plain: [request.method, request.request_method].join(",")
  end
end
"##,
    ),
    ("app/views/sub_things/helped.html.erb", "<p><%= alert %></p>\n"),
    ("app/views/things/headers.html.erb", "<p><%= @location %></p>\n"),
    ("app/views/logins/shown.html.erb", "<p><%= @session %></p>\n"),
    (
        TEST_PATH,
        r##"require "test_helper"

class ThingsControllerTest < ActionDispatch::IntegrationTest
  test "an action named as a part of the response" do
    get "/things/status"
    assert_response :accepted
    assert_equal "{\"open\":true,\"at\":\"status\"}", response.body
    get "/things/notice"
    assert_equal "a notice, given", response.body
    get "/things/location"
    assert_redirected_to "/things/notice"
    get "/things/headers"
    assert_response :success
    assert_includes response.body, "<p>Kyoto</p>"
  end

  test "a helper named as a part of the response" do
    get "/things/other"
    assert_response :success
    assert_equal "from the app", response.body
    get "/sub_things/show"
    assert_equal "sub from the app!", response.body
    get "/sub_things/guarded"
    assert_equal "marked,sub from the app,sub from the app,sub from the app", response.body
    get "/sub_things/helped"
    assert_includes response.body, "<p>helped</p>"
  end

  test "an ivar named as the request's state" do
    get "/logins/start", params: { q: "1" }
    assert_equal "mine,own,1", response.body
    get "/logins/after"
    assert_equal "ann,mine", response.body
    get "/logins/shown"
    assert_includes response.body, "<p>live</p>"
  end

  test "an ivar a concern or a rescue sets" do
    get "/logins/tracked"
    assert_equal "tracked,1", response.body
    get "/logins/raised"
    assert_equal "rescued bad \"1\"", response.body
  end

  test "the verb the client sent" do
    get "/logins/verb"
    assert_equal "GET,GET", response.body
    post "/logins/verb", params: { _method: "patch" }
    assert_equal "POST,PATCH", response.body
  end
end
"##,
    ),
];

pub fn app() -> emit_and_run::Overlay {
    let app = emit_and_run::real_blog().edit(
        "config/routes.rb",
        "  root \"articles#index\"\n",
        "  root \"articles#index\"\n  get \"/things/status\", to: \"things#status\"\n  get \"/things/notice\", to: \"things#notice\"\n  get \"/things/location\", to: \"things#location\"\n  get \"/things/headers\", to: \"things#headers\"\n  get \"/things/other\", to: \"things#other\"\n  get \"/sub_things/show\", to: \"sub_things#show\"\n  get \"/sub_things/guarded\", to: \"sub_things#guarded\"\n  get \"/sub_things/helped\", to: \"sub_things#helped\"\n  get \"/logins/start\", to: \"logins#start\"\n  get \"/logins/after\", to: \"logins#after\"\n  get \"/logins/shown\", to: \"logins#shown\"\n  get \"/logins/tracked\", to: \"logins#tracked\"\n  get \"/logins/raised\", to: \"logins#raised\"\n  get \"/logins/verb\", to: \"logins#verb\"\n  patch \"/logins/verb\", to: \"logins#verb\"\n",
    );
    FILES.iter().fold(app, |app, (path, content)| app.write(path, content))
}
