//! The native half of `emit_and_run::array_answering_scope`.

use super::array_answering_scope_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_scope_that_maps_its_rows_answers_their_values_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("array answering scope passed"), "{}", run.stdout);
}
