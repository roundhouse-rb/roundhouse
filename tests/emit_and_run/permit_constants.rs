//! `permit` with a list kept in a controller constant, and `fetch` of a key not sent.

use super::permit_constants_app;

#[test]
fn a_controllers_own_list_permits_as_in_rails() {
    permit_constants_app::app().run_test(permit_constants_app::TEST).assert_passes();
}

/// The keys are known only at the run, so the request's own hash filters them.
#[test]
fn a_list_a_method_works_out_permits_too() {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"/pick\", to: \"picks#create\"\n")
        .write(
            "app/controllers/picks_controller.rb",
            "class PicksController < ApplicationController\n  def create\n    render json: params.require(:pick).permit(allowed)\n  end\n\n  private\n\n  def allowed\n    keys = [:a]\n    keys << :b if params[:more]\n    keys\n  end\nend\n",
        )
        .write(
            "test/controllers/picks_controller_test.rb",
            "require \"test_helper\"\n\nclass PicksControllerTest < ActionDispatch::IntegrationTest\n  test \"pick\" do\n    post \"/pick\", params: { more: \"1\", pick: { a: \"x\", b: \"y\", c: \"z\" } }\n    assert_equal({ \"a\" => \"x\", \"b\" => \"y\" }, JSON.parse(response.body))\n  end\nend\n",
        )
        .run_test("test/controllers/picks_controller_test.rb")
        .assert_passes();
}

/// The controller as emitted, and the errors reported beside it.
fn picks(body: &str) -> (String, Vec<String>) {
    let (emitted, errors) = super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"/pick\", to: \"picks#create\"\n")
        .write("app/controllers/picking_controller.rb", "class PickingController < ApplicationController\n  FIELDS = %i[a admin].freeze\nend\n")
        .write(
            "app/controllers/picks_controller.rb",
            &format!("class PicksController < PickingController\n{body}\n  def create\n    picked = params.require(:pick).permit(FIELDS)\n    render plain: picked.to_h.keys.join\n  end\nend\n"),
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    (std::fs::read_to_string(emitted.join("app/controllers/picks_controller.rb")).expect("controller"), errors)
}

/// Neither the first list nor the parent's longer one is written in the place of a constant with more than one value.
#[test]
fn a_constant_with_more_than_one_value_stays_a_constant() {
    let (source, _) = picks("  FIELDS = %i[a].freeze\n  PicksController::FIELDS = %i[a b].freeze\n");
    assert!(source.contains("permit(") && source.contains("FIELDS)"), "{source}");
    let (source, errors) = picks("  FIELDS = %i[a].freeze if Rails.env.test?\n");
    assert!(source.contains("permit(") && source.contains("FIELDS)"), "{source}");
    assert!(errors.iter().any(|e| e.contains("PicksController::FIELDS")), "{errors:?}");
    let (source, _) = picks("");
    assert!(!source.contains("permit("), "the parent's own list is the literal: {source}");
}
