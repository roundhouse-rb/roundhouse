use super::safe_navigation_on_false_app::{SCRIPT, app};

#[test]
fn safe_navigation_calls_through_a_false_receiver() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
