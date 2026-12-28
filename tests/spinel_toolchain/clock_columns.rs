//! The native half of `emit_and_run::clock_columns`.

use super::clock_columns_app::{TEST, app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_time_column_is_a_time_of_day_natively() {
    let run = app(false).run_spinel_with_db(&script(false));
    run.assert_passes();
    assert!(run.stdout.contains("time columns passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_time_column_is_read_in_the_apps_zone_natively() {
    let run = app(true).run_spinel_with_db(&script(true));
    run.assert_passes();
    assert!(run.stdout.contains("time columns passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_time_column_is_loaded_submitted_and_rendered_natively() {
    app(true).run_spin_test(TEST).assert_passes();
}
