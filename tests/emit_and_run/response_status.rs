use super::response_status_app::{TEST, app};

#[test]
fn a_status_written_to_the_response_is_the_renders() {
    app().run_test(TEST).assert_passes();
}
