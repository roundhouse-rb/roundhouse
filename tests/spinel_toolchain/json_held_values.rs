//! The Spinel lane of `emit_and_run::json_held_values`.

use super::json_held_values_app::*;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn json_values_changed_in_place_are_saved_on_spinel() {
    let run = app(false).run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
