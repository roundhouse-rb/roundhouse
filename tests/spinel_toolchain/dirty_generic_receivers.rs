//! The native half of `emit_and_run::dirty_generic_receivers`.

use super::dirty_generic_receivers_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn dirtys_generic_forms_answer_on_a_record_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dirty passed"), "{}", run.stdout);
}
