//! The native half of `emit_and_run::increment_touch`.

use super::increment_touch_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_counter_with_touch_moves_the_row_s_own_value_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("increment touch passed"), "{}", run.stdout);
}
