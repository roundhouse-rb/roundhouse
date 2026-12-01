//! The native half of `support/dirty_will_change.rs`.

use super::dirty_will_change_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn will_change_bang_marks_the_column_for_the_next_save_natively() {
    let run = contract::overlay().run_spinel_with_db(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
