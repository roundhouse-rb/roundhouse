//! An action over one that answers.

use super::super_that_renders_app;

#[test]
fn a_super_that_answered_is_not_answered_over() {
    super_that_renders_app::app().run_test(super_that_renders_app::TEST).assert_passes();
}
