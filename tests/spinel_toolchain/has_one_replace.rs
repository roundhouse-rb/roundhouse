use super::has_one_replace_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_has_one_builder_replaces_and_saves_as_active_record_does_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("has_one replace passed"), "{}", run.stdout);
}
