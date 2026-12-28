//! `unsaved_id_present_app` in the Spinel binary.

use super::unsaved_id_present_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_unsaved_record_id_is_not_present() {
    let run = unsaved_id_present_app::app().run_spinel_with_db(unsaved_id_present_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
