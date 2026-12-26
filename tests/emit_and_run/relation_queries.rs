use super::relation_queries_app::{app, SCRIPT};

#[test]
fn relation_methods_answer_as_active_records_do() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("relation queries passed"), "{}", run.stdout);
}
