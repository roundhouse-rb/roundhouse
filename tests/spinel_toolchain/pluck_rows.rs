//! The native half of `emit_and_run::pluck_rows`.

use super::pluck_rows_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn pluck_reads_rows_held_in_memory_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("pluck rows passed"), "{}", run.stdout);
}
