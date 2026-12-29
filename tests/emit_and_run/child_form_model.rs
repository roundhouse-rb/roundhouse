use super::child_form_model_app::{TEST, app};

#[test]
fn a_has_manys_child_fields_are_written_for_its_model() {
    app().run_test(TEST).assert_passes();
}
