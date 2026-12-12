//! The app `tests/params_as_json.rs` and `tests/params_as_json_spinel.rs`
//! share: a controller reading `as_json` / `to_json` off two permit
//! helpers, one flat and one with nested permits.

const CONTROLLER: &str = r#"class ProbesController < ApplicationController
  def flat
    render json: new_attrs.as_json
  end

  def nested
    render json: nested_attrs.as_json
  end

  def encoded
    render plain: nested_attrs.to_json
  end

  private

  def new_attrs
    params.require(:probe).permit(:name, :kind)
  end

  def nested_attrs
    params.require(:probe).permit(:name, tags: [], meta: [:a])
  end
end
"#;

const ROUTES: &str = "  root \"articles#index\"\n  post \"probes/flat\", to: \"probes#flat\"\n  post \"probes/nested\", to: \"probes#nested\"\n  post \"probes/encoded\", to: \"probes#encoded\"\n";

const TEST: &str = r#"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "a permitted key the request left out is absent, an unpermitted one dropped" do
    post probes_flat_url, params: { probe: { name: "a", admin: "1" } }
    assert_equal({ "name" => "a" }, JSON.parse(response.body))
  end

  test "every provided permitted key" do
    post probes_flat_url, params: { probe: { name: "a", kind: "b" } }
    assert_equal({ "name" => "a", "kind" => "b" }, JSON.parse(response.body))
  end

  test "nested permits are a Hash and an Array" do
    post probes_nested_url, params: { probe: { name: "a", tags: ["x", "y"], meta: { a: "1", b: "2" }, admin: "1" } }
    assert_equal({ "name" => "a", "tags" => ["x", "y"], "meta" => { "a" => "1" } }, JSON.parse(response.body))
  end

  test "to_json is the JSON of that Hash" do
    post probes_encoded_url, params: { probe: { name: "a", tags: ["x"], meta: { a: "1", b: "2" } } }
    assert_equal({ "name" => "a", "tags" => ["x"], "meta" => { "a" => "1" } }, JSON.parse(response.body))
  end
end
"#;

pub fn app() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write("test/controllers/probes_controller_test.rb", TEST)
}
