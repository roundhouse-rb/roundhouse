//! The native half of `emit_and_run::relation_past_array`.

use super::relation_past_array_app::{SCRIPT, WANT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_chain_step_after_a_loaded_read_finds_a_relation_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
