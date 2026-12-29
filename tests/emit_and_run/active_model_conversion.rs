//! `ActiveModel::Naming` and `ActiveModel::Conversion` in a class of the app's own.

use super::active_model_conversion_contract as contract;

#[test]
fn a_class_answers_what_the_two_modules_give_it() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED, "stderr:\n{}", run.stderr);
}

#[test]
fn such_a_class_broadcasts() {
    let run = contract::overlay().run_ruby(contract::BROADCASTS);
    run.assert_passes();
    assert_eq!(run.stdout, contract::SENT, "stderr:\n{}", run.stderr);
}
