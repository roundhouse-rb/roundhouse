//! The native half of `emit_and_run::dup_after_initialize`.

use super::dup_after_initialize_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn dup_runs_after_initialize_on_the_source_state_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
