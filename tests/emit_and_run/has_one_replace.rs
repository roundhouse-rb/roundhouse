use super::has_one_replace_app::{app, SCRIPT};

#[test]
fn a_has_one_builder_replaces_and_saves_as_active_record_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("has_one replace passed"), "{}", run.stdout);
}
