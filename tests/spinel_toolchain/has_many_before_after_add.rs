//! `has_many_before_after_add_app` in the Spinel binary.

use super::has_many_before_after_add_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn the_callbacks_run_around_each_add() {
    let run = has_many_before_after_add_app::app().run_spinel_with_db(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::EXPECTED), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn the_adds_beside_them_are_as_rails() {
    let run = has_many_before_after_add_app::near_app().run_spinel_with_db(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::NEAR_EXPECTED), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_list_beside_a_record_is_added_record_by_record() {
    let run = has_many_before_after_add_app::pushed_app().run_spinel_with_db(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::PUSHED_EXPECTED), "{}", run.stdout);
}
