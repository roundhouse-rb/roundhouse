//! The Spinel lane of `emit_and_run::interpolated_constantize`.

use super::interpolated_constantize_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_relation_on_an_interpolated_constantize_runs_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("interpolated constantize passed"), "{}", run.stdout);
}
