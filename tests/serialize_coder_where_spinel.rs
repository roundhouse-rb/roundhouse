//! Selected by the native CI planner; its runner executes ignored native tests.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/serialize_coder_where.rs"]
mod contract;

#[test]
#[ignore = "native CI suite; requires Spinel"]
fn a_where_on_a_coded_column_compares_the_dumped_value_on_spinel() {
    contract::app().run_spinel_with_db(&contract::script()).assert_passes();
}
