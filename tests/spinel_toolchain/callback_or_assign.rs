//! The Spinel lane of `emit_and_run::callback_or_assign`.

use super::callback_or_assign_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_or_assign_in_a_callback_fills_only_an_unset_column_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
