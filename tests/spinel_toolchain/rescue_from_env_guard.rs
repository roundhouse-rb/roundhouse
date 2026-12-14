//! The Spinel lane of `emit_and_run::rescue_from_env_guard`.

use super::rescue_from_env_guard_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_rescue_from_under_a_rails_env_condition_handles_as_the_environment_says_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
