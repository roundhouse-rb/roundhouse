//! An action, a helper and an ivar with a name of the runtime's controller.

use super::framework_named_actions_app;

#[test]
fn a_name_the_runtime_controller_has_stays_the_apps() {
    framework_named_actions_app::app().run_test(framework_named_actions_app::TEST_PATH).assert_passes();
}
