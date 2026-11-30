//! The Spinel lane of `emit_and_run::json_update_columns`.

use super::json_update_columns_app::*;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn update_columns_forgets_an_in_place_change_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
