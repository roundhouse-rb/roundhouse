use super::built_accessor_send_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_built_accessor_name_reads_and_writes_the_models_accessor_on_spinel() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("built accessor passed"), "{}", run.stdout);
}
