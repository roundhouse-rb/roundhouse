use super::emit_and_run;
use super::param_value_ops_app::{SCRIPT, app};

#[test]
fn a_parameter_answers_as_the_list_number_or_file_it_holds() {
    let run = app().run_ruby(&format!("require_relative \"app/controllers/returns_controller\"\n{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("param value ops passed"), "{}", run.stdout);
}

/// Where Rails' Parameters, or its uploaded file, answer something else than what is emitted for them.
#[test]
fn a_parameter_s_read_that_answers_otherwise_stays_reported() {
    for (read, name) in [
        ("select.with_index { true }", "with_index"),
        ("select! { true }", "select!"),
        ("tempfile", "tempfile"),
        ("content_type", "content_type"),
    ] {
        let errors = emit_and_run::real_blog()
            .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"/reads\", to: \"reads#show\"\n")
            .write(
                "app/controllers/reads_controller.rb",
                &format!("class ReadsController < ApplicationController\n  def show\n    read = params[:loan][:ids].{read}\n    render plain: read.to_s\n  end\nend\n"),
            )
            .check_errors();
        assert!(errors.iter().any(|e| e.contains(&format!("`{name}`"))), "{read}: {errors:?}");
    }
}
