//! The native half of `support/dirty_changed_attributes.rs`.

use super::dirty_changed_attributes_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn changed_attributes_answers_each_pending_value_before_the_change_natively() {
    let run = contract::overlay().run_spinel_with_db(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
