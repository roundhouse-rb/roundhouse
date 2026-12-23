use super::built_accessor_send_app::{app, SCRIPT};

#[test]
fn a_built_accessor_name_reads_and_writes_the_models_accessor() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("built accessor passed"), "{}", run.stdout);
}
