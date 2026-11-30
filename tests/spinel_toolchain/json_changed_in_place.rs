//! The Spinel lane of `emit_and_run::json_changed_in_place`.

use super::json_changed_in_place_app::*;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn json_changed_in_place_is_saved_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
