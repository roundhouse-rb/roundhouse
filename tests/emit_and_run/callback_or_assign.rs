//! The Ruby lane of `support/callback_or_assign_app.rs`.

use super::callback_or_assign_app::{SCRIPT, app};

#[test]
fn an_or_assign_in_a_callback_fills_only_an_unset_column() {
    app().run_ruby(SCRIPT).assert_passes();
}
