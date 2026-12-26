//! The native half of `support/lockbox_app.rs`.

use super::lockbox_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_encrypted_attribute_answers_as_the_gem_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("lockbox passed"), "{}", run.stdout);
}
