//! The native half of `emit_and_run::formless_collection_select`.

use super::formless_collection_select_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_collection_select_outside_a_form_reads_the_pages_record_natively() {
    app().run_spin_test(TEST).assert_passes();
}
