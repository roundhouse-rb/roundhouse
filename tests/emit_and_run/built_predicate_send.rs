//! A model's predicate called by a name built when it runs answers as Ruby's `public_send` does, a private one
//! refused.

use super::built_predicate_send_app::{app, SCRIPT};

#[test]
fn a_built_predicate_name_calls_the_models_method() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("built predicate passed"), "{}", run.stdout);
}
