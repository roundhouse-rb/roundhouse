use super::dup_after_initialize_app::{SCRIPT, app};

#[test]
fn dup_runs_after_initialize_on_the_source_state() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
