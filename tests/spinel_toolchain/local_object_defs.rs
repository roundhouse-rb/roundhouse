//! The native half of `support/local_object_defs_app.rs`.

use super::local_object_defs_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_method_of_one_object_answers_as_ruby_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("object methods passed"), "{}", run.stdout);
}
