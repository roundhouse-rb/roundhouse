//! `unsaved_id_present_app` on CRuby.

use super::unsaved_id_present_app;

#[test]
fn an_unsaved_record_id_is_not_present() {
    let run = unsaved_id_present_app::app().run_ruby(unsaved_id_present_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
