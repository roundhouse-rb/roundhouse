//! The native half of `support/dirty_changes_applied.rs`.

use super::dirty_changes_applied_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn changes_applied_moves_the_pending_changes_to_the_last_save_natively() {
    let run = contract::overlay().run_spinel_with_db(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
