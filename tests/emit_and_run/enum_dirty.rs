//! The Ruby half of `support/enum_dirty.rs`.

use super::enum_dirty_contract as contract;

#[test]
fn an_enum_column_is_changed_only_when_its_label_is() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(contract::RAILS), "want\n{}\ngot\n{}", contract::RAILS, run.stdout);
}
