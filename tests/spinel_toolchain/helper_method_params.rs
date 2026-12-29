//! The native half of `emit_and_run::helper_method_params`.

use super::helper_method_params_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_view_reads_the_request_where_a_controller_declares_params_a_helper_natively() {
    app().run_spin_test(TEST).assert_passes();
}
