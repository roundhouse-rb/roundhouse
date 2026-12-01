//! The Spinel lane of `emit_and_run::layout_controller_name`.

use super::layout_controller_name_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_layout_reads_the_actions_controller_and_action_name_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
