//! `as_json` on a params helper that ends in `.reverse_merge(...)`.
//!
//! Ingest spells `<chain>.reverse_merge(defaults)` as
//! `defaults.merge(<chain>)`. The analyzer typed that call as the
//! defaults literal's Hash, so `helper.as_json` was rewritten to
//! `ActiveSupport::JSON.jsonable(helper)` before the params lowering
//! saw it, and the helper's params struct raised at request time
//! ("values are not supported yet"). Rails answers a `Parameters`: the
//! permitted keys the request sent plus the defaults.
//!
//! The merge the reverse_merge lowers to used to count as a write on the
//! params class, which kept the class off its value map: `as_json` and
//! `to_h` then listed every permitted key, with `""` for one the request
//! neither sent nor defaulted, on that helper and on every other helper
//! sharing the class.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use roundhouse::project::BuildTarget;

#[path = "support/params_reverse_merge_app.rs"]
mod params_reverse_merge_app;
use params_reverse_merge_app::app;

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

/// Defaults the value map holds beside the request's values: a number a
/// model write still reads, a `.compact` before the defaults, and the
/// multiparameter keys (`kind(1i)`) of a default the chain does not
/// permit, which Rails' `permit` never kept.
const DEFAULTS_CONTROLLER: &str = r#"class DefaultsController < ApplicationController
  def number_json
    render json: comment_params.as_json
  end

  def number_new
    comment = Comment.new(comment_params)
    render json: { article_id: comment.article_id, commenter: comment.commenter }
  end

  def compacted
    render json: compacted_params.as_json
  end

  def multiparameter
    render json: { as_json: multiparameter_params.as_json, to_h: multiparameter_params.to_h }
  end

  private

  def comment_params
    params.require(:comment).permit(:commenter, :body).reverse_merge({ article_id: 7 })
  end

  def compacted_params
    params.require(:gadget).permit(:name, :kind).compact.reverse_merge({ kind: "basic" })
  end

  def multiparameter_params
    params.require(:widget).permit(:name).reverse_merge({ kind: "basic" })
  end
end
"#;

const DEFAULTS_TEST: &str = r#"require "test_helper"

class DefaultsControllerTest < ActionDispatch::IntegrationTest
  test "a number default answers as_json" do
    post defaults_number_json_url, params: { comment: { commenter: "a" } }
    assert_equal({ "article_id" => 7, "commenter" => "a" }, JSON.parse(response.body))
  end

  test "a model built from the helper takes a number default" do
    post defaults_number_new_url, params: { comment: { commenter: "a" } }
    assert_equal({ "article_id" => 7, "commenter" => "a" }, JSON.parse(response.body))
  end

  test "compact drops a sent nil before the default goes in" do
    post defaults_compacted_url, params: { gadget: { name: "a", kind: nil } }, as: :json
    assert_equal({ "kind" => "basic", "name" => "a" }, JSON.parse(response.body))
  end

  test "a default the chain does not permit drops its multiparameter keys" do
    post defaults_multiparameter_url, params: { widget: { name: "a", "kind(1i)" => "9" } }
    assert_equal({ "kind" => "basic", "name" => "a" }, JSON.parse(response.body)["as_json"])
    assert_equal({ "kind" => "basic", "name" => "a" }, JSON.parse(response.body)["to_h"])
  end
end
"#;

#[test]
fn reverse_merge_defaults_beside_the_request_on_ruby() {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"defaults/number_json\", to: \"defaults#number_json\"\n  post \"defaults/number_new\", to: \"defaults#number_new\"\n  post \"defaults/compacted\", to: \"defaults#compacted\"\n  post \"defaults/multiparameter\", to: \"defaults#multiparameter\"\n")
        .write("app/controllers/defaults_controller.rb", DEFAULTS_CONTROLLER)
        .write("test/controllers/defaults_controller_test.rb", DEFAULTS_TEST)
        .run_test("test/controllers/defaults_controller_test.rb")
        .assert_passes();
}
