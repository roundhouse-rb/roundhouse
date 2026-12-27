//! `tests/emit_and_run/framework_named_actions.rs` in the Spinel binary.

use super::framework_named_actions_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_name_the_runtime_controller_has_stays_the_apps() {
    framework_named_actions_app::app().run_spin_test(framework_named_actions_app::TEST_PATH).assert_passes();
}
