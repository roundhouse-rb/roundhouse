//! The native half of `support/prepended_form_app.rs`.

use super::prepended_form_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_form_with_a_prepended_initialize_answers_as_rails_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("prepended forms passed"), "{}", run.stdout);
}
