//! #2519: a library body's `Const.class_eval { def … }` and
//! `Const.instance_eval { def … }` define their methods on the class or
//! module the constant names. The native half is
//! `spinel_toolchain::const_class_eval_defs`.

use super::const_class_eval_defs_contract as contract;

#[test]
fn a_lib_files_const_class_eval_defines_its_methods() {
    let run = contract::lib_app().run_ruby(contract::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("const class_eval passed"), "{}", run.stdout);
}

#[test]
fn a_source_gems_const_class_eval_defines_its_methods() {
    let run = contract::gem_app().run_ruby(contract::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("const class_eval passed"), "{}", run.stdout);
}

#[test]
fn a_const_class_eval_an_opening_would_answer_differently_stays_dropped() {
    let run = contract::refused_app().run_ruby(contract::REFUSED_ASSERTIONS);
    run.assert_runs_reporting(contract::DROPPED);
    assert_eq!(run.errors.len(), 3, "{}", run.errors.join("\n"));
    assert!(run.stdout.contains("const class_eval refusals passed"), "{}", run.stdout);
}
