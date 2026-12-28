//! Columns named by a String in the Spinel binary; the Ruby twin is `tests/emit_and_run/picked_columns.rs`.

use super::picked_columns_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_picked_column_is_read_as_rails_reads_it() {
    picked_columns_app::app().run_spin_test(picked_columns_app::TEST_PATH).assert_passes();
}
