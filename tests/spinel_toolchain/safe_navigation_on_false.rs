//! The Spinel lane of `emit_and_run::safe_navigation_on_false`.

use super::safe_navigation_on_false_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn safe_navigation_calls_through_a_false_receiver_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
