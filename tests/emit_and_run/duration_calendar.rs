use super::duration_calendar_app::{app, SCRIPT};

#[test]
fn a_duration_moves_a_time_by_the_calendar() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("duration calendar passed"), "{}", run.stdout);
}
