//! The native half of `emit_and_run::temporal_column_default`.

use super::temporal_column_default_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_date_or_time_columns_default_is_a_new_records_value_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("temporal defaults passed"), "{}", run.stdout);
}
