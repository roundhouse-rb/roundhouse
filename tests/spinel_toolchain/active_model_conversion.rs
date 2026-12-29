//! `ActiveModel::Naming` and `ActiveModel::Conversion` in a class of the app's own, compiled natively. One program, as each
//! is a build of its own.

use super::active_model_conversion_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_class_answers_what_the_two_modules_give_it_natively() {
    let run = contract::overlay().run_spinel(&format!("def names\n{}end\nnames\n{}", contract::SCRIPT, contract::BROADCASTS));
    run.assert_passes();
    assert_eq!(run.stdout, format!("{}{}", contract::EXPECTED, contract::SENT), "stderr:\n{}", run.stderr);
}
