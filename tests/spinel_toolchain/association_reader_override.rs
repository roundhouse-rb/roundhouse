use super::association_reader_override_app::{app, ANSWERS, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_models_own_reader_of_an_association_is_the_one_called_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(ANSWERS), "{}", run.stdout);
}
