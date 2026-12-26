//! A partial an action renders itself reads the action's ivars (#777).

use super::action_rendered_partial_app as contract;

#[test]
fn a_partial_rendered_by_an_action_reads_its_ivars() {
    let mut script = String::from("require \"stringio\"\n");
    for (path, body) in contract::PAGES {
        script.push_str(&format!(
            "status, _headers, body = Main.run_rack(\"REQUEST_METHOD\" => \"GET\", \"PATH_INFO\" => {path:?}, \"QUERY_STRING\" => \"\", \"rack.input\" => StringIO.new(\"\"))\n\
             text = body.to_a.join.strip\nraise \"{path}: #{{status}} #{{text}}\" unless status == 200 && text == {body:?}\n"
        ));
    }
    contract::app().run_ruby(&script).assert_passes();
}

/// The emitted program does not render these as Rails does, so the partial's read stays reported.
#[test]
fn a_partial_render_the_lowering_does_not_bind_keeps_the_error() {
    for options in [
        "partial: \"articles/unbound\", collection: [1, 2], as: :row",
        "partial: \"articles/unbound\", object: 1",
        "partial: \"articles/unbound\", layout: \"articles/frame\"",
        "partial: \"articles/unbound\", locals: held",
    ] {
        let errors = contract::app()
            .write("app/views/articles/_unbound.html.erb", "<%= @unbound %>\n")
            .write("app/views/articles/_frame.html.erb", "<%= yield %>\n")
            .write(
                "app/controllers/unbounds_controller.rb",
                &format!("class UnboundsController < ApplicationController\n  def show\n    held = {{ row: 1 }}\n    @unbound = held.size.to_s\n    render {options}\n  end\nend\n"),
            )
            .edit("config/routes.rb", "Rails.application.routes.draw do\n", "Rails.application.routes.draw do\n  get \"/unbound\", to: \"unbounds#show\"\n")
            .check_errors();
        assert!(errors.iter().any(|e| e.contains("@unbound has no known type")), "{options}: {errors:#?}");
    }
}
