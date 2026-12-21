//! The Spinel lane of `emit_and_run::loaded_framework_branch`.

use super::loaded_framework_branch_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_branch_on_a_loaded_framework_runs_natively() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
