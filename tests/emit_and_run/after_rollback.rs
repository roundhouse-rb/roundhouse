use super::after_rollback_app::{SCRIPT, app};

#[test]
fn a_rolled_back_record_runs_its_after_rollback() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("after_rollback passed"), "{}", run.stdout);
}
