//! The app `tests/params_reverse_merge_as_json.rs` and
//! `tests/params_reverse_merge_as_json_spinel.rs` share: a permit helper
//! ending in `.reverse_merge(...)`, and a plain one sharing its class.

const CONTROLLER: &str = r#"class GadgetsController < ApplicationController
  def plain
    render json: { as_json: plain_params.as_json, to_h: plain_params.to_h }
  end

  def merged
    render json: { as_json: merged_params.as_json, to_h: merged_params.to_h }
  end

  private

  def plain_params
    params.require(:gadget).permit(:name, :kind)
  end

  def merged_params
    params.require(:gadget).permit(:name, :kind).reverse_merge({ kind: "basic" }).tap { |p| p.require(:name) }
  end
end
"#;

const TEST: &str = r#"require "test_helper"

class GadgetsControllerTest < ActionDispatch::IntegrationTest
  test "the permitted keys the request sent plus the defaults" do
    post gadgets_merged_url, params: { gadget: { name: "a", admin: "1" } }
    body = JSON.parse(response.body)
    assert_equal({ "kind" => "basic", "name" => "a" }, body["as_json"])
    assert_equal(["kind", "name"], body["as_json"].keys)
    assert_equal({ "kind" => "basic", "name" => "a" }, body["to_h"])
  end

  test "a sent key wins over its default" do
    post gadgets_merged_url, params: { gadget: { name: "a", kind: "pro" } }
    assert_equal({ "kind" => "pro", "name" => "a" }, JSON.parse(response.body)["as_json"])
  end

  test "a helper sharing the class answers only the keys the request sent" do
    post gadgets_plain_url, params: { gadget: { name: "a", admin: "1" } }
    assert_equal({ "as_json" => { "name" => "a" }, "to_h" => { "name" => "a" } }, JSON.parse(response.body))
  end
end
"#;

pub fn app() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"gadgets/plain\", to: \"gadgets#plain\"\n  post \"gadgets/merged\", to: \"gadgets#merged\"\n")
        .write("app/controllers/gadgets_controller.rb", CONTROLLER)
        .write("test/controllers/gadgets_controller_test.rb", TEST)
}
