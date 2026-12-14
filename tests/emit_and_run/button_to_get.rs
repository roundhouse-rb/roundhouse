use super::button_to_get_app::{TEST, app};

#[test]
fn a_get_button_to_is_a_get_form_without_the_token() {
    app().run_test(TEST).assert_passes();
}
