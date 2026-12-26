//! The Ruby half of `support/guarded_calls_app.rs`.

use super::guarded_calls_app::{app, script};

#[test]
fn a_call_respond_to_guards_answers_as_rails() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("guarded calls passed"), "{}", run.stdout);
}
