//! The native half of `emit_and_run::format_arms`.

use super::format_arms_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_arm_whose_block_answers_runs_in_its_format_natively() {
    app().run_spin_test(TEST).assert_passes();
}
