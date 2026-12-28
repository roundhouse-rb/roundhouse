//! `polymorphic_condition_values_app` in the Spinel binary.

use super::polymorphic_condition_values_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_list_a_relation_and_a_called_value_keep_their_types() {
    let run = polymorphic_condition_values_app::app().run_spinel_with_db(polymorphic_condition_values_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(polymorphic_condition_values_app::EXPECTED), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_bare_key_and_a_type_of_its_own_are_compared_as_rails_does() {
    let run = polymorphic_condition_values_app::app().run_spinel_with_db(polymorphic_condition_values_app::KEYS_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(polymorphic_condition_values_app::KEYS_EXPECTED), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn what_is_deleted_by_it_is_of_its_type() {
    let run = polymorphic_condition_values_app::app().run_spinel_with_db(polymorphic_condition_values_app::FINDERS_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(polymorphic_condition_values_app::FINDERS_EXPECTED), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn its_type_and_its_key_are_replaced_apart() {
    let run = polymorphic_condition_values_app::app().run_spinel_with_db(polymorphic_condition_values_app::MERGES_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(polymorphic_condition_values_app::MERGES_EXPECTED), "{}", run.stdout);
}
