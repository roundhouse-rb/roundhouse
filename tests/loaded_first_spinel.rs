//! Selected by the native CI planner; its runner executes ignored native tests.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/loaded_first.rs"]
mod contract;

#[test]
#[ignore = "native CI suite; requires Spinel"]
fn first_on_a_loaded_relation_answers_its_own_record_on_spinel() {
    contract::app().run_spinel_with_db(contract::SCRIPT).assert_passes();
}
