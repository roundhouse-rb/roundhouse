//! An action over one that answers.

use super::super_that_renders_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_super_that_answered_is_not_answered_over() {
    super_that_renders_app::app().run_spin_test(super_that_renders_app::TEST).assert_passes();
}
