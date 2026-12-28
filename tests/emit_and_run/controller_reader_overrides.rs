//! The Ruby lane of `support/controller_reader_overrides_app.rs`.

use super::controller_reader_overrides_app::{ACTION_ANSWERS, ACTION_SCRIPT, NAME_ANSWERS, NAME_SCRIPT, app};

#[path = "../support/prerequisite.rs"]
mod prerequisite;

/// The emitted class answered its own name as a literal, whatever the app's `controller_name` said.
#[test]
fn a_controllers_own_controller_name_is_kept() {
    let run = app().run_ruby(NAME_SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), NAME_ANSWERS, "{}", run.stdout);
}

/// `params[:action]` is the route's action, not what the app's `action_name` answers.
#[test]
fn params_action_is_the_routes_under_an_own_action_name() {
    let run = app().run_ruby(ACTION_SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), ACTION_ANSWERS, "{}", run.stdout);
}

#[test]
fn the_answers_are_rails_own() {
    let Some(answers) = app().requests_under_rails(&[], "", &[("/pages", ""), ("/leaves", ""), ("/notes", "")]) else {
        return prerequisite::missing("controller reader overrides: Rails is not installed");
    };
    let bodies: Vec<&str> = answers.iter().map(|a| a[1].as_str().unwrap_or_default()).collect();
    assert_eq!(bodies.join("\n"), format!("{NAME_ANSWERS}\n{ACTION_ANSWERS}"), "{answers:?}");
}
