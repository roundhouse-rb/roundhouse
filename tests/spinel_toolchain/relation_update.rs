//! The native half of `emit_and_run::relation_update`.

use super::relation_update_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn update_on_a_relation_updates_each_row_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("relation update passed"), "{}", run.stdout);
}
