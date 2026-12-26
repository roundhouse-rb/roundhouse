//! The Spinel half of `support/belongs_to_builders_app.rs`.

use super::belongs_to_builders_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_belongs_to_builds_and_reloads_as_rails_does_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("builders passed"), "{}", run.stdout);
}
