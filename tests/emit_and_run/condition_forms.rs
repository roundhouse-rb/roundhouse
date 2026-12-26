use super::condition_forms_app::{app, SCRIPT};

#[test]
fn a_condition_is_asked_however_it_is_written() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("conditions passed"), "{}", run.stdout);
}
