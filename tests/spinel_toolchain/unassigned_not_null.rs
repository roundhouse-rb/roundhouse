//! The Spinel lane of `emit_and_run::unassigned_not_null`.

use super::unassigned_not_null_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_not_null_column_never_assigned_is_refused_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
