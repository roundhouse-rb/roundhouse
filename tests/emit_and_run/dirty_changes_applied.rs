//! The Ruby half of `support/dirty_changes_applied.rs`.

use super::dirty_changes_applied_contract as contract;

#[test]
fn changes_applied_moves_the_pending_changes_to_the_last_save() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
