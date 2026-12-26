use super::enum_values_app::{app, SCRIPT};

#[test]
fn a_query_answers_an_enum_by_its_label() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("enum values passed"), "{}", run.stdout);
}
