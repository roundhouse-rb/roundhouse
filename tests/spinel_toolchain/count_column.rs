//! The Spinel lane of `emit_and_run::count_column`.

use super::count_column_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn count_with_a_column_counts_it_in_sql_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
