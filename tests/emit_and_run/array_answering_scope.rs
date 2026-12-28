use super::array_answering_scope_app::{SCRIPT, app};

#[test]
fn a_scope_that_maps_its_rows_answers_their_values() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("array answering scope passed"), "{}", run.stdout);
}
