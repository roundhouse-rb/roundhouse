//! The native half of `support/update_all_sql_literal.rs`.

use super::update_all_sql_literal_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn update_all_writes_an_arel_sql_value_as_sql_natively() {
    let run = contract::overlay().run_spinel_with_db(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
