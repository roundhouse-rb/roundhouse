//! The Ruby half of `support/update_all_sql_literal.rs`.

use super::update_all_sql_literal_contract as contract;

#[test]
fn update_all_writes_an_arel_sql_value_as_sql() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
