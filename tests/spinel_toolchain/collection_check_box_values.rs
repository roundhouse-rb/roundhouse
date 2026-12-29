//! The native half of `emit_and_run::collection_check_box_values`.

use super::collection_check_box_values_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn check_boxes_over_other_values_are_written_as_rails_writes_them_natively() {
    app().run_spin_test(TEST).assert_passes();
}
