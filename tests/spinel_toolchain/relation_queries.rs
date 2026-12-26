use super::relation_queries_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn relation_methods_answer_as_active_records_do_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("relation queries passed"), "{}", run.stdout);
}
