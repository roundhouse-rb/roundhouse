//! The native half of `emit_and_run::sti_subclass_associations`.

use super::sti_subclass_associations_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_subclass_s_associations_are_its_own_records_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("subclass associations passed"), "{}", run.stdout);
}
