//! The native half of `emit_and_run::stdlib_rexml_include`.

use super::stdlib_rexml_include_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn rexml_classes_named_through_include_run_natively() {
    let run = contract::app()
        .without_rbs("Spinel applies the app's Comment#initialize seed to REXML::Comment.new; reduced to that one .rbs line, not yet to a standalone repro")
        .run_spinel_slim(&[], contract::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("rexml passed"), "{}", run.stdout);
}
