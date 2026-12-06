//! The native half of `emit_and_run::const_class_eval_defs` (#2519).

use super::const_class_eval_defs_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_lib_files_const_class_eval_defines_its_methods_natively() {
    let run = contract::lib_app().run_spinel(contract::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("const class_eval passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_source_gems_const_class_eval_defines_its_methods_natively() {
    let run = contract::gem_app().run_spinel(contract::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("const class_eval passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_const_class_eval_an_opening_would_answer_differently_stays_dropped_natively() {
    let run = contract::refused_app().run_spinel(contract::REFUSED_ASSERTIONS);
    run.assert_runs_reporting(contract::DROPPED);
    assert_eq!(run.errors.len(), 3, "{}", run.errors.join("\n"));
    assert!(run.stdout.contains("const class_eval refusals passed"), "{}", run.stdout);
}
