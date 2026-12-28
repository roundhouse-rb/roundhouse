//! The Spinel lane of `emit_and_run::names_by_action`.

use super::names_by_action_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn each_action_finds_the_class_its_name_builds_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
