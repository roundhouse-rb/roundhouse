use super::increment_touch_app::{SCRIPT, app};

#[test]
fn a_counter_with_touch_moves_the_row_s_own_value() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("increment touch passed"), "{}", run.stdout);
}
