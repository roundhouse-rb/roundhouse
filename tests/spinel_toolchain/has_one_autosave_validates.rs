//! `has_one_autosave_validates_app` in the Spinel binary.

use super::has_one_autosave_validates_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn has_one_autosave_validates_its_record() {
    let run = has_one_autosave_validates_app::app().run_spinel_with_db(has_one_autosave_validates_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
