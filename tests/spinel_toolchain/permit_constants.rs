//! `tests/emit_and_run/permit_constants.rs` in the Spinel binary.

use super::permit_constants_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_controllers_own_list_permits_as_in_rails() {
    permit_constants_app::app().run_spin_test(permit_constants_app::TEST).assert_passes();
}
