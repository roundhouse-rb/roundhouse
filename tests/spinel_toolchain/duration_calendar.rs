use super::duration_calendar_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_duration_moves_a_time_by_the_calendar_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("duration calendar passed"), "{}", run.stdout);
}
