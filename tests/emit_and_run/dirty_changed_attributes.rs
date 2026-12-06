//! The Ruby half of `support/dirty_changed_attributes.rs`.

use super::dirty_changed_attributes_contract as contract;

#[test]
fn changed_attributes_answers_each_pending_value_before_the_change() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
