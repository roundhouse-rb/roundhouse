//! `as_json` on a params helper that ends in `.reverse_merge(...)`.
//!
//! Ingest spells `<chain>.reverse_merge(defaults)` as
//! `defaults.merge(<chain>)`. The analyzer typed that call as the
//! defaults literal's Hash, so `helper.as_json` was rewritten to
//! `ActiveSupport::JSON.jsonable(helper)` before the params lowering
//! saw it, and the helper's params struct raised at request time
//! ("values are not supported yet"). Rails answers a `Parameters`: the
//! permitted keys the request sent plus the defaults.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const CONTROLLER: &str = r#"class GadgetsController < ApplicationController
  def merged
    render json: { as_json: merged_params.as_json }
  end

  private

  def merged_params
    params.require(:gadget).permit(:name, :kind).reverse_merge({ kind: "basic" }).tap { |p| p.require(:name) }
  end
end
"#;

const TEST: &str = r#"require "test_helper"

class GadgetsControllerTest < ActionDispatch::IntegrationTest
  test "the permitted keys the request sent plus the defaults" do
    post gadgets_merged_url, params: { gadget: { name: "a", admin: "1" } }
    assert_equal({ "as_json" => { "name" => "a", "kind" => "basic" } }, JSON.parse(response.body))
  end
end
"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"gadgets/merged\", to: \"gadgets#merged\"\n")
        .write("app/controllers/gadgets_controller.rb", CONTROLLER)
        .write("test/controllers/gadgets_controller_test.rb", TEST)
}

#[test]
fn as_json_on_a_reverse_merged_helper_answers_the_keys_on_ruby() {
    app().run_test("test/controllers/gadgets_controller_test.rb").assert_passes();
}

/// The call stays on the helper for the params lowering to read, on the
/// Ruby and Spinel targets alike.
#[test]
fn the_call_is_not_lowered_to_jsonable() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let (emitted, _) = app().emit(target);
        let controller = std::fs::read_to_string(emitted.join("app/controllers/gadgets_controller.rb")).expect("emitted controller");
        assert!(!controller.contains("jsonable(self.merged_params)"), "{target:?}:\n{controller}");
    }
}
