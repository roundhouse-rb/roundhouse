use super::format_arms_app::{TEST, app};

#[test]
fn an_arm_whose_block_answers_runs_in_its_format() {
    app().run_test(TEST).assert_passes();
}

/// Rails raises for a format no `Mime::Type` has as its symbol, an extension included.
#[test]
fn an_arm_named_by_an_extension_is_refused() {
    for name in ["jpg", "txt", "yml"] {
        let (_dir, errors) = super::emit_and_run::real_blog()
            .write(
                "app/controllers/aliases_controller.rb",
                &format!("class AliasesController < ApplicationController\n  def index\n    respond_to do |format|\n      format.html {{ head :ok }}\n      format.{name} {{ head :ok }}\n    end\n  end\nend\n"),
            )
            .emit(roundhouse::build_target::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains(&format!("format.{name}"))), "{name}: {errors:?}");
    }
}
