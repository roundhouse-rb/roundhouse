//! The Ruby lane of `support/unassigned_not_null_app.rs`.

use super::unassigned_not_null_app::{SCRIPT, app};

#[test]
fn a_not_null_column_never_assigned_is_refused() {
    app().run_ruby(SCRIPT).assert_passes();
}
