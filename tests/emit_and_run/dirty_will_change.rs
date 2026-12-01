//! The Ruby half of `support/dirty_will_change.rs`.

use super::dirty_will_change_contract as contract;

#[test]
fn will_change_bang_marks_the_column_for_the_next_save() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
