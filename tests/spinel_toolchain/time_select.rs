//! The native half of `support/time_select_app.rs`.

use super::time_select_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_time_select_renders_as_rails_does_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("time_select passed"), "{}", run.stdout);
}
