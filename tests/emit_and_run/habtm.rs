use super::habtm_app::{app, SCRIPT};

#[test]
fn a_has_and_belongs_to_many_answers_as_active_record_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("habtm passed"), "{}", run.stdout);
}
