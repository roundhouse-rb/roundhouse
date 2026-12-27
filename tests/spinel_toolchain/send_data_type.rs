//! The native half of `emit_and_run::send_data_type`.

use super::send_data_type_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn sent_data_and_files_are_typed_and_named_as_rails_does_natively() {
    app().run_spin_test(TEST).assert_passes();
}
