//! The Ruby half of `support/run_callbacks_app.rs`.

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::run_callbacks_app::{app, script};

#[test]
fn a_record_s_callbacks_run_from_outside_as_rails_runs_them() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("callbacks passed"), "{}", run.stdout);
}

/// The expected lines are what the installed Rails answers now.
#[test]
fn rails_answers_the_expected_lines() {
    let oracle = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/run_callbacks/oracle.rb");
    let out = super::emit_and_run::ruby().args(["-W0", oracle, "--check"]).output().expect("ruby runs");
    if out.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&out.stdout).trim());
        return;
    }
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}
