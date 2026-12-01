//! The Ruby lane of `support/layout_controller_name_app.rs`.

use super::layout_controller_name_app::{TEST, app};

#[test]
fn a_layout_reads_the_actions_controller_and_action_name() {
    app().run_test(TEST).assert_passes();
}
