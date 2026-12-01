//! Selected by the native CI planner; its runner executes ignored native tests.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/typed_store_rails.rs"]
mod contract;

#[test]
#[ignore = "native CI suite; requires Spinel"]
fn a_typed_store_reads_and_writes_as_the_gem_does_on_spinel() {
    contract::app()
        .run_spinel_with_db(&format!("{}raise \"got: #{{got.inspect}}\" unless got.inspect == {:?}\nputs \"typed_store passed\"\n", contract::SCRIPT, contract::WANT))
        .assert_passes();
}
