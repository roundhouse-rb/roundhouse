//! How controllers name rescued errors in a list, clear and read the flash, and send bodies, files and cache headers, as
//! Rails 8.1.4 answers: `TEST` passes unchanged in the same app under Rails.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/answers_controller_test.rb";

const FILES: &[(&str, &str)] = &[
    (
        "app/lib/outage.rb",
        r##"module Outage
  class Down < StandardError; end
  class Slow < StandardError; end
  class Named < StandardError; end
  CONNECTION_ERRORS = [Down, IOError].freeze
end
"##,
    ),
    (
        "app/controllers/concerns/handles_slow.rb",
        r##"module HandlesSlow
  extend ActiveSupport::Concern
  included do
    rescue_from(*[Outage::Slow], with: ->(e) { render plain: "slow #{e.message}", status: :gateway_timeout })
  end
end
"##,
    ),
    (
        "app/controllers/answers_controller.rb",
        r##"class AnswersController < ApplicationController
  OWN = [KeyError].freeze
  rescue_from StandardError, with: :broad
  rescue_from "Outage::Named", with: :named
  rescue_from(*Outage::CONNECTION_ERRORS, with: :down)
  rescue_from(*OWN, ArgumentError) { |e| render plain: "own #{e.class}", status: :bad_request }
  include HandlesSlow

  def failing
    case params[:how]
    when "down" then raise Outage::Down, "d"
    when "eof" then raise EOFError, "e"
    when "own" then raise KeyError, "k"
    when "arg" then raise ArgumentError, "a"
    when "slow" then raise Outage::Slow, "s"
    when "named" then raise Outage::Named, "n"
    else raise "other"
    end
  end

  def count
    render plain: 5
  end

  def set
    flash[:notice] = "n"
    flash[:error] = "e"
    head :ok
  end

  def seen
    render plain: [flash.any?, flash.to_hash.slice("alert", "error", "notice").keys.sort.join("+")].join(",")
  end

  def cleared
    flash.clear
    render plain: flash.empty?.to_s
  end

  def updated
    flash.update("error" => "u")
    render plain: flash[:error].to_s
  end

  def uncached
    expires_in 1.hour, public: true
    expires_now
    render plain: "x"
  end

  def nothing
    render body: nil, status: :not_found
  end

  def data
    send_data "a,b", filename: "x.csv", type: "text/csv"
  end

  def file
    send_file Rails.root.join("config/routes.rb").to_s, type: "text/plain", disposition: nil
  end

  private

  def broad(error)
    render plain: "broad #{error.message}", status: :internal_server_error
  end

  def named
    head :conflict
  end

  def down
    head :service_unavailable
  end
end
"##,
    ),
    (
        TEST,
        r##"require "test_helper"

class AnswersControllerTest < ActionDispatch::IntegrationTest
  test "a list of rescued errors" do
    get "/answers/failing", params: { how: "down" }
    assert_response :service_unavailable
    get "/answers/failing", params: { how: "eof" }
    assert_response :service_unavailable
    get "/answers/failing", params: { how: "own" }
    assert_response :bad_request
    assert_equal "own KeyError", response.body
    get "/answers/failing", params: { how: "arg" }
    assert_equal "own ArgumentError", response.body
    get "/answers/failing", params: { how: "slow" }
    assert_response :gateway_timeout
    assert_equal "slow s", response.body
    get "/answers/failing", params: { how: "named" }
    assert_response :conflict
    get "/answers/count"
    assert_equal "5", response.body
    get "/answers/failing", params: { how: "none" }
    assert_response :internal_server_error
    assert_equal "broad other", response.body
  end

  test "the flash" do
    get "/answers/set"
    get "/answers/seen"
    assert_equal "true,error+notice", response.body
    get "/answers/seen"
    assert_equal "false,", response.body
    get "/answers/set"
    get "/answers/cleared"
    assert_equal "true", response.body
    get "/answers/updated"
    assert_equal "u", response.body
    get "/answers/seen"
    assert_equal "true,error", response.body
  end

  test "headers" do
    get "/answers/uncached"
    assert_equal "no-cache", response.headers["Cache-Control"]
    get "/answers/nothing"
    assert_response :not_found
    assert_equal "", response.body
    assert_equal "text/plain", response.media_type
    get "/answers/data"
    assert_equal "binary", response.headers["Content-Transfer-Encoding"]
    get "/answers/file"
    assert_equal "binary", response.headers["Content-Transfer-Encoding"]
    assert_equal "no-cache", response.headers["Cache-Control"]
  end
end
"##,
    ),
];

pub fn app() -> emit_and_run::Overlay {
    let app = emit_and_run::real_blog().edit(
        "config/routes.rb",
        "  root \"articles#index\"\n",
        "  root \"articles#index\"\n  get \"/answers/failing\", to: \"answers#failing\"\n  get \"/answers/set\", to: \"answers#set\"\n  get \"/answers/count\", to: \"answers#count\"\n  get \"/answers/seen\", to: \"answers#seen\"\n  get \"/answers/cleared\", to: \"answers#cleared\"\n  get \"/answers/updated\", to: \"answers#updated\"\n  get \"/answers/uncached\", to: \"answers#uncached\"\n  get \"/answers/nothing\", to: \"answers#nothing\"\n  get \"/answers/data\", to: \"answers#data\"\n  get \"/answers/file\", to: \"answers#file\"\n",
    );
    FILES.iter().fold(app, |app, (path, text)| app.write(path, text))
}
