use super::active_model_validation_app::{app, SCRIPT};

#[test]
fn a_form_object_validates_as_active_model_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("active model passed"), "{}", run.stdout);
}
