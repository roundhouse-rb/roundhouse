//! The native half of `emit_and_run::serializable_resource_answers`.

use super::serializable_resource_answers_app as answers;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_serializable_resource_answers_as_the_gem_does_natively() {
    let run = answers::overlay().run_spinel_with_db(&format!("{}{}", answers::CHECK, answers::ASSERTIONS));
    run.assert_passes();
    assert!(run.stdout.contains("resource answers OK"), "stdout:\n{}\nstderr:\n{}", run.stdout, run.stderr);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_configured_json_adapter_roots_a_resource_natively() {
    let run = answers::configured("ActiveModelSerializers.config.adapter = :json\n")
        .run_spinel_with_db(&format!("{}{}", answers::CHECK, answers::CONFIGURED_ASSERTIONS));
    run.assert_passes();
    assert!(run.stdout.contains("configured adapter OK"), "stdout:\n{}\nstderr:\n{}", run.stdout, run.stderr);
}
