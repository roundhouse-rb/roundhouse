use super::habtm_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_has_and_belongs_to_many_answers_as_active_record_does_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("habtm passed"), "{}", run.stdout);
}
