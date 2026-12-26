use super::active_model_validation_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_form_object_validates_as_active_model_does_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("active model passed"), "{}", run.stdout);
}
