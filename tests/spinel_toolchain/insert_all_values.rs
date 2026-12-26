//! The native half of `emit_and_run::insert_all_values`.

use super::insert_all_values_app as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn bulk_inserts_answer_as_rails_does_natively() {
    let run = contract::app().run_spinel_with_db(contract::DRIVER);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED, "stderr:\n{}", run.stderr);
}
