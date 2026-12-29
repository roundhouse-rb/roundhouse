use super::helper_method_params_app::{TEST, app};

#[test]
fn a_view_reads_the_request_where_a_controller_declares_params_a_helper() {
    app().run_test(TEST).assert_passes();
}

/// A `params` of the controller's own is what the declaration shows its views, whose keys are its own.
#[test]
fn a_controllers_own_params_stay_declared() {
    let own = |defined: &str| format!("class LoansController < ApplicationController\n  helper_method :params\n{defined}\n  def index\n  end\nend\n");
    for defined in [
        "\n  def params = { from: \"own\" }\n",
        "  attr_reader :params\n",
        "  delegate :params, to: :shelf\n\n  def shelf = ShelfList.new\n",
    ] {
        let (emitted, _errors) = app()
            .write("app/controllers/loans_controller.rb", &own(defined))
            .write("app/views/loans/index.html.erb", "<p><%= params[:from] %></p>\n")
            .write("app/views/desks/index.html.erb", "<p>desks</p>\n")
            .write("app/views/shelves/index.html.erb", "<p>shelves</p>\n")
            .emit(roundhouse::project::BuildTarget::Ruby);
        let view = std::fs::read_to_string(emitted.join("app/views/loans/index.rb")).unwrap();
        assert!(view.contains("params[:from]"), "{defined}: {view}");
    }
}
