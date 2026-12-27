//! The Spinel lane of `emit_and_run::composite_key`.

use super::composite_key_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_join_model_keyed_on_both_columns_runs_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
