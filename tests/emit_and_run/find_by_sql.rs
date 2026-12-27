use super::find_by_sql_app::{app, SCRIPT};

#[test]
fn a_statement_answers_records() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("statements passed"), "{}", run.stdout);
}

/// Its runtime is the ruby family's alone.
#[test]
fn find_by_sql_is_reported_for_a_strict_target() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("find_by_sql")), "{errors:#?}");
}
