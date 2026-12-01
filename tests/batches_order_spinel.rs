//! Selected by the native CI planner; its runner executes ignored native tests.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/batches_order.rs"]
mod contract;

#[test]
#[ignore = "native CI suite; requires Spinel"]
fn batches_walk_the_primary_key_whatever_the_scope_orders_on_spinel() {
    contract::app().run_spinel_with_db(contract::SCRIPT).assert_passes();
}
