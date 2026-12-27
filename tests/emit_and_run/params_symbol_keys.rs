use super::params_symbol_keys_app::{TEST, app};

#[test]
fn a_controllers_params_are_found_by_symbol_keys() {
    app().run_test(TEST).assert_passes();
}

/// A `permit` looks its names up as Strings, so a Symbol the merge added stood beside the request's own key, which came
/// through. The answers are Rails 8.1.4's.
#[test]
fn a_key_merged_before_a_permit_replaces_the_requests() {
    let controller = r#"class MergesController < ApplicationController
  def show
    permitted = params.merge(a: "ours").permit(:a, :page)
    render plain: [
      permitted[:a], permitted.dig(:a), permitted.values_at(:a, :page), permitted.except(:page).keys,
      params.except(:page).merge(a: "ours", z: "new").permit(:a, :page, :z).to_h,
      params.merge(a: "ours").slice(:a, :page).permit(:a)[:a],
      params.merge(b: { c: "ours" }).permit(b: [:c]).to_h, params.merge(b: [{ c: "ours" }]).permit(b: [:c]).to_h, params.permit(:a)[:a]
    ].inspect
  end
end
"#;
    let test = r#"require "test_helper"

class MergesControllerTest < ActionDispatch::IntegrationTest
  test "merges" do
    get "/merges?a=1&b[c]=2&b[d]=3&page=1"
    assert_equal %q(["ours", "ours", ["ours", "1"], ["a"], {"a" => "ours", "z" => "new"}, "ours", {"b" => {"c" => "ours"}}, {"b" => [{"c" => "ours"}]}, "1"]), response.body
  end
end
"#;
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/merges\", to: \"merges#show\"\n")
        .write("app/controllers/merges_controller.rb", controller)
        .write("test/controllers/merges_controller_test.rb", test)
        .run_test("test/controllers/merges_controller_test.rb")
        .assert_passes();
}
