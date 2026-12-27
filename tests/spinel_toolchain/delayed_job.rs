//! The Spinel half of `support/delayed_job_app.rs`.

use super::delayed_job_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_delayed_call_is_a_row_the_gem_s_worker_runs_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("delayed_job passed"), "{}", run.stdout);
}
