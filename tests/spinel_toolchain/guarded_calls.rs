//! The native half of `support/guarded_calls_app.rs`.

use super::guarded_calls_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_call_respond_to_guards_answers_as_rails_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("guarded calls passed"), "{}", run.stdout);
}
