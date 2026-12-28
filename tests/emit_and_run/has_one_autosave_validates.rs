//! `has_one_autosave_validates_app` on CRuby.

use super::has_one_autosave_validates_app;

#[test]
fn has_one_autosave_validates_its_record() {
    let run = has_one_autosave_validates_app::app().run_ruby(has_one_autosave_validates_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
