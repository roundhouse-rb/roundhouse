//! `as_json` and `to_json` on a permitted params value (#2184).
//!
//! Rails' `Parameters#as_json` answers the permitted keys the request
//! provided, String-keyed: an unpermitted key is dropped, a permitted
//! key the request left out is absent, and a nested permit
//! (`tags: []`, `meta: [:a]`) stays an Array or a Hash cut to its
//! listed keys. `to_json` is the JSON of that Hash.
//!
//! The synthesized `<X>Params` class answered `as_json` with its `to_h`,
//! which holds every permitted scalar (`""` for one not provided) and no
//! nested key, and only when the helper was named `<x>_params`: a helper
//! under another name (`new_attrs`) kept `.as_json` on the class, which
//! has none ("undefined method 'as_json' for an instance of
//! WidgetParams"), and `to_json` was never lowered. Both now read the
//! class's value map, the provided permitted keys.
//!
//! The Spinel run of the same app is `tests/params_as_json_spinel.rs`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/params_as_json_app.rs"]
mod params_as_json_app;
#[path = "support/value_map_inflection_app.rs"]
mod value_map_inflection_app;

use roundhouse::project::BuildTarget;

#[test]
fn as_json_and_to_json_answer_the_provided_permitted_keys_on_ruby() {
    params_as_json_app::app().run_test("test/controllers/probes_controller_test.rb").assert_passes();
}

/// The emitted calls, on every Ruby-family target: no `.as_json` left on
/// a params class whose `as_json` is not the request's values, and
/// `to_json` encodes the Hash.
#[test]
fn the_calls_read_the_value_map() {
    for target in [BuildTarget::Ruby, BuildTarget::Jruby, BuildTarget::Spinel] {
        let (emitted, _) = params_as_json_app::app().emit(target);
        let controller = std::fs::read_to_string(emitted.join("app/controllers/probes_controller.rb")).expect("emitted controller");
        assert!(controller.contains("self.new_attrs.to_h"), "{target:?}:\n{controller}");
        assert!(controller.contains("self.nested_attrs.to_h"), "{target:?}:\n{controller}");
        assert!(!controller.contains(".as_json"), "{target:?}:\n{controller}");
        assert!(!controller.contains(".to_json"), "{target:?}:\n{controller}");
    }
}

/// A helper that returns one of two different permit lists has no one
/// params class: its `as_json` is not rewritten as either class's.
#[test]
fn a_helper_branching_between_two_lists_is_not_read_as_either() {
    let controller = r#"class ProbesController < ApplicationController
  def flat
    render json: new_attrs.as_json
  end

  private

  def new_attrs
    if params[:wide]
      params.require(:probe).permit(:name, :kind)
    else
      params.require(:probe).permit(:name)
    end
  end
end
"#;
    let app = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probes/flat\", to: \"probes#flat\"\n")
        .write("app/controllers/probes_controller.rb", controller);
    let (emitted, _) = app.emit(BuildTarget::Ruby);
    let out = std::fs::read_to_string(emitted.join("app/controllers/probes_controller.rb")).expect("emitted controller");
    assert!(!out.contains("self.new_attrs.to_h"), "{out}");
}

/// A `<x>_params` helper the controller inherits: its `to_json` answers
/// the provided permitted keys (the demand scan and the call-site
/// rewrite read the same helper set).
const INHERITED_CONTROLLERS: &[(&str, &str)] = &[
    ("app/controllers/probe_base_controller.rb", r#"class ProbeBaseController < ApplicationController
  private

  def probe_params
    params.require(:probe).permit(:name, :kind)
  end
end
"#),
    ("app/controllers/probe_children_controller.rb", r#"class ProbeChildrenController < ProbeBaseController
  def inherited
    render plain: probe_params.to_json
  end
end
"#),
];

const INHERITED_TEST: &str = r#"require "test_helper"

class ProbeChildrenControllerTest < ActionDispatch::IntegrationTest
  test "an inherited helper's to_json" do
    post probe_children_inherited_url, params: { probe: { name: "a", admin: "1" } }
    assert_equal({ "name" => "a" }, JSON.parse(response.body))
  end
end
"#;

#[test]
fn an_inherited_helper_answers_the_provided_keys_on_ruby() {
    let mut app = emit_and_run::real_blog().edit(
        "config/routes.rb",
        "  root \"articles#index\"\n",
        "  root \"articles#index\"\n  post \"probe_children/inherited\", to: \"probe_children#inherited\"\n",
    );
    for (path, source) in INHERITED_CONTROLLERS {
        app = app.write(path, source);
    }
    app.write("test/controllers/probe_children_controller_test.rb", INHERITED_TEST)
        .run_test("test/controllers/probe_children_controller_test.rb")
        .assert_passes();
}

/// A local bound to a params helper's value (`attrs = new_attrs`): its
/// `as_json` answers the provided permitted keys too.
#[test]
fn a_local_bound_to_a_helpers_value_answers_the_provided_keys_on_ruby() {
    let controller = r#"class ProbesController < ApplicationController
  def bound
    attrs = new_attrs
    render json: attrs.as_json
  end

  private

  def new_attrs
    params.require(:probe).permit(:name, :kind)
  end
end
"#;
    let test = r#"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "a local bound to a helper's value" do
    post probes_bound_url, params: { probe: { kind: "b", admin: "1" } }
    assert_equal({ "kind" => "b" }, JSON.parse(response.body))
  end
end
"#;
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probes/bound\", to: \"probes#bound\"\n")
        .write("app/controllers/probes_controller.rb", controller)
        .write("test/controllers/probes_controller_test.rb", test)
        .run_test("test/controllers/probes_controller_test.rb")
        .assert_passes();
}

/// A subclass that writes into the value of the `<x>_params` helper it
/// inherits, while its parent's `as_json` asks for that list's value
/// map: the write keeps the list a record, which has the writers.
#[test]
fn a_write_into_an_inherited_helpers_value_keeps_its_writers_on_ruby() {
    let parent = r#"class ProbeBaseController < ApplicationController
  def parent_json
    render json: probe_params.as_json
  end

  private

  def probe_params
    params.require(:probe).permit(:name, :kind)
  end
end
"#;
    let child = r#"class ProbeChildrenController < ProbeBaseController
  def write
    attrs = probe_params
    attrs[:name] = "changed"
    render json: attrs.to_h
  end
end
"#;
    let test = r#"require "test_helper"

class ProbeChildrenControllerTest < ActionDispatch::IntegrationTest
  test "a child writes into an inherited helper's value" do
    post probe_children_write_url, params: { probe: { name: "a", kind: "b" } }
    assert_equal({ "name" => "changed", "kind" => "b" }, JSON.parse(response.body))
  end
end
"#;
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probe_children/write\", to: \"probe_children#write\"\n")
        .write("app/controllers/probe_base_controller.rb", parent)
        .write("app/controllers/probe_children_controller.rb", child)
        .write("test/controllers/probe_children_controller_test.rb", test)
        .run_test("test/controllers/probe_children_controller_test.rb")
        .assert_passes();
}

/// A subclass override of the parent's `<x>_params` helper that returns
/// no permit list is not the parent's params class: its `as_json` and
/// `to_json` stay as written, though the parent's own `as_json` asks for
/// the list's value map.
const OVERRIDING_PARENT: &str = r#"class ProbeBaseController < ApplicationController
  def parent_json
    render json: probe_params.as_json
  end

  private

  def probe_params
    params.require(:probe).permit(:name, :kind)
  end
end
"#;

fn overriding_child(actions: &str) -> String {
    format!("class ProbeChildrenController < ProbeBaseController\n{actions}\n  private\n\n  def probe_params\n    \"fixed\"\n  end\nend\n")
}

#[test]
fn a_non_permit_override_keeps_its_to_json_on_ruby() {
    let child = overriding_child("  def encoded\n    render plain: probe_params.to_json\n  end\n");
    let test = r#"require "test_helper"

class ProbeChildrenControllerTest < ActionDispatch::IntegrationTest
  test "to_json of a non-permit override" do
    post probe_children_encoded_url, params: { probe: { name: "a" } }
    assert_equal "\"fixed\"", response.body
  end
end
"#;
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probe_children/encoded\", to: \"probe_children#encoded\"\n")
        .write("app/controllers/probe_base_controller.rb", OVERRIDING_PARENT)
        .write("app/controllers/probe_children_controller.rb", &child)
        .write("test/controllers/probe_children_controller_test.rb", test)
        .run_test("test/controllers/probe_children_controller_test.rb")
        .assert_passes();
}

#[test]
fn a_non_permit_override_keeps_its_as_json() {
    let child = overriding_child("  def inherited\n    render json: probe_params.as_json\n  end\n");
    let (emitted, _) = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probe_children/inherited\", to: \"probe_children#inherited\"\n")
        .write("app/controllers/probe_base_controller.rb", OVERRIDING_PARENT)
        .write("app/controllers/probe_children_controller.rb", &child)
        .emit(BuildTarget::Ruby);
    let out = std::fs::read_to_string(emitted.join("app/controllers/probe_children_controller.rb")).expect("emitted controller");
    assert!(out.contains("self.probe_params.as_json"), "{out}");
    assert!(!out.contains("probe_params.to_h"), "{out}");
}

/// A parent action whose helper a subclass overrides: the subclass runs
/// the inherited action with its own helper, so neither the action's
/// `to_json` nor the parent's JSON demand reads the parent's list. A
/// non-permit override answers its own JSON.
#[test]
fn an_inherited_action_keeps_to_json_for_an_overriding_helper_on_ruby() {
    let parent = r#"class ProbeBaseController < ApplicationController
  def encoded
    render plain: probe_params.to_json
  end

  private

  def probe_params
    params.require(:probe).permit(:name, :kind)
  end
end
"#;
    let child = r#"class ProbeChildrenController < ProbeBaseController
  private

  def probe_params
    "fixed"
  end
end
"#;
    let test = r#"require "test_helper"

class ProbeChildrenControllerTest < ActionDispatch::IntegrationTest
  test "an inherited action's to_json through a non-permit override" do
    post probe_children_encoded_url, params: { probe: { name: "a" } }
    assert_equal "\"fixed\"", response.body
  end
end
"#;
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probe_children/encoded\", to: \"probe_children#encoded\"\n")
        .write("app/controllers/probe_base_controller.rb", parent)
        .write("app/controllers/probe_children_controller.rb", child)
        .write("test/controllers/probe_children_controller_test.rb", test)
        .run_test("test/controllers/probe_children_controller_test.rb")
        .assert_passes();
}

/// A subclass override written as a bare Hash is built as the parent's
/// params record through its writers: the parent's `as_json` does not
/// make that list a value map, which has none.
#[test]
fn a_bare_hash_override_keeps_its_writers_on_ruby() {
    let child = r#"class ProbeChildrenController < ProbeBaseController
  def hashed
    render json: probe_params.to_h
  end

  private

  def probe_params
    { name: "fixed" }
  end
end
"#;
    let test = r#"require "test_helper"

class ProbeChildrenControllerTest < ActionDispatch::IntegrationTest
  test "a bare-Hash override" do
    post probe_children_hashed_url, params: { probe: { name: "a" } }
    assert_response :success
    assert_equal "fixed", JSON.parse(response.body)["name"]
  end
end
"#;
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probe_children/hashed\", to: \"probe_children#hashed\"\n")
        .write("app/controllers/probe_base_controller.rb", OVERRIDING_PARENT)
        .write("app/controllers/probe_children_controller.rb", child)
        .write("test/controllers/probe_children_controller_test.rb", test)
        .run_test("test/controllers/probe_children_controller_test.rb")
        .assert_passes();
}

/// The same inherited action when another parent action looks a key up
/// on the helper's value (`key?`), so the list has a value map before
/// the controller lowering runs: the early value-read pass must not
/// encode the parent's `to_json` through the parent's helper either.
/// The subclass's non-permit override still answers its own JSON.
#[test]
fn an_inherited_action_keeps_to_json_for_an_overriding_helper_with_value_demand_on_ruby() {
    let parent = r#"class ProbeBaseController < ApplicationController
  def encoded
    render plain: probe_params.to_json
  end

  def named
    render plain: probe_params.key?(:name).to_s
  end

  private

  def probe_params
    params.require(:probe).permit(:name, :kind)
  end
end
"#;
    let child = r#"class ProbeChildrenController < ProbeBaseController
  private

  def probe_params
    "fixed"
  end
end
"#;
    let test = r#"require "test_helper"

class ProbeChildrenControllerTest < ActionDispatch::IntegrationTest
  test "an inherited action's to_json through a non-permit override, with value demand" do
    post probe_children_encoded_url, params: { probe: { name: "a" } }
    assert_equal "\"fixed\"", response.body
  end
end
"#;
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"probe_children/encoded\", to: \"probe_children#encoded\"\n")
        .write("app/controllers/probe_base_controller.rb", parent)
        .write("app/controllers/probe_children_controller.rb", child)
        .write("test/controllers/probe_children_controller_test.rb", test)
        .run_test("test/controllers/probe_children_controller_test.rb")
        .assert_passes();
}

/// A String inflection on the value map's `[]` read: the String's
/// inflection, and NoMethodError for nil (a key the request left out) or
/// an Integer, as Rails answers. The grounded runtime helpers answer
/// `""` or `"123"` for those, so the read goes through the class's
/// String check first.
#[test]
fn an_inflection_on_a_value_map_read_answers_as_rails_on_ruby() {
    let script = format!("require_relative \"app/controllers/probes_controller\"\n{}", value_map_inflection_app::SCRIPT);
    let run = value_map_inflection_app::app().run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("value map inflection passed"), "{}\n{}", run.stdout, run.stderr);
}

/// An inflection with an argument (`remove(pattern)`) on the value map's
/// read: the argument runs, and raises its own exception, before the
/// method fails on a key the request left out, as in Ruby.
#[test]
fn an_inflection_argument_runs_before_a_nil_read_fails_on_ruby() {
    let script = format!("require_relative \"app/controllers/probes_controller\"\n{}", value_map_inflection_app::ORDER_SCRIPT);
    let run = value_map_inflection_app::app().run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("value map argument order passed"), "{}\n{}", run.stdout, run.stderr);
}
