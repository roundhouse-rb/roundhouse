//! The native half of `emit_and_run::gem_reopen_source` (#2093).

use super::gem_reopen_source_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_reopened_gem_class_runs_natively() {
    let run = contract::local_app().run_spinel(contract::LOCAL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("reopen passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gem_class_reopened_for_a_constant_and_an_include_runs_natively() {
    let run = contract::extras_app().run_spinel(contract::EXTRAS_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("extras passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gem_class_reopened_in_an_initializer_runs_natively() {
    let run = contract::initializer_app().run_spinel(contract::LOCAL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("reopen passed"), "{}", run.stdout);
}

// Not a loop in the test above: a shared build is planned from the first app a test compiles, so the second compiled alone.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gem_class_reopened_compactly_in_an_initializer_runs_natively() {
    let run = contract::compact_initializer_app().run_spinel(contract::LOCAL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("reopen passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gem_class_class_evaled_in_an_initializer_runs_natively() {
    let run = contract::class_eval_app().run_spinel(contract::LOCAL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("reopen passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gem_class_class_evaled_in_to_prepare_runs_natively() {
    let run = contract::to_prepare_class_eval_app().run_spinel(contract::LOCAL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("reopen passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gem_class_class_evaled_in_to_prepare_before_a_later_reopening_runs_natively() {
    let run = contract::to_prepare_class_eval_before_later_reopen_app().run_spinel(contract::LOCAL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("reopen passed"), "{}", run.stdout);
}
