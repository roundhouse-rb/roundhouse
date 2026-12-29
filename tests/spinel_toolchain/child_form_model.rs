//! The native half of `emit_and_run::child_form_model`.

use super::child_form_model_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_has_manys_child_fields_are_written_for_its_model_natively() {
    app().run_spin_test(TEST).assert_passes();
}
