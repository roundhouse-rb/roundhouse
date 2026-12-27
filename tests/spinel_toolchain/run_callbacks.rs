//! The Spinel half of `support/run_callbacks_app.rs`.

use super::run_callbacks_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_record_s_callbacks_run_from_outside_as_rails_runs_them_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("callbacks passed"), "{}", run.stdout);
}
