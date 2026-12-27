//! What a controller asks its request and its cookies, as Rails 8.1.4 answers: `TEST` passes unchanged in the same app
//! under Rails.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/asks_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/asks/place\", to: \"asks#place\"\n  get \"/asks/sender\", to: \"asks#sender\"\n  delete \"/asks/verb\", to: \"asks#verb\"\n  get \"/asks/verb\", to: \"asks#verb\"\n  get \"/asks/jar\", to: \"asks#jar\"\n",
        )
        .write(
            "app/controllers/asks_controller.rb",
            r##"class AsksController < ApplicationController
  def place
    render plain: [request.host, request.port, request.host_with_port, request.scheme, request.base_url, request.url, request.port_string].join(" ")
  end

  def sender
    render plain: [request.ip, request.origin.inspect, request.accept_language.inspect, request.has_header?("HTTP_ORIGIN"), request.local?].join(" ")
  end

  def verb
    render plain: [request.delete?, request.get?, request.request_method_symbol.inspect, request.xml_http_request?, request.GET["a"]].join(" ")
  end

  def jar
    cookies[:kept] = "k"
    held = cookies.key?(:kept)
    gone = cookies.delete(:kept)
    render plain: [held, gone, cookies.key?(:kept), cookies.fetch(:none, "d")].join(" ")
  end
end
"##,
        )
        .write(
            TEST,
            r##"require "test_helper"

class AsksControllerTest < ActionDispatch::IntegrationTest
  test "where the request came to" do
    get "/asks/place"
    assert_equal "www.example.com 80 www.example.com http http://www.example.com http://www.example.com/asks/place ", response.body
    host! "app.example.com:3000"
    get "/asks/place"
    assert_equal "app.example.com 3000 app.example.com:3000 http http://app.example.com:3000 http://app.example.com:3000/asks/place :3000", response.body
  end

  test "who sent it" do
    get "/asks/sender"
    assert_equal "127.0.0.1 nil nil false true", response.body
    get "/asks/sender", headers: { "Origin" => "https://o.test", "Accept-Language" => "ja" }
    assert_equal "127.0.0.1 \"https://o.test\" \"ja\" true true", response.body
  end

  test "its verb" do
    delete "/asks/verb"
    assert_equal "true false :delete false ", response.body
    get "/asks/verb", params: { a: "1" }
    assert_equal "false true :get false 1", response.body
  end

  test "its cookies" do
    get "/asks/jar"
    assert_equal "true k false d", response.body
  end
end
"##,
        )
}
