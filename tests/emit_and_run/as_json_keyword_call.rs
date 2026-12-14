use super::as_json_keyword_call_app::{TEST, app, app_runtime_comments, app_runtime_comments_escaped};

#[test]
fn an_as_json_called_with_an_option_renders_the_key_it_adds() {
    app().run_test(TEST).assert_passes();
}

#[test]
fn nested_records_without_a_writer_go_through_the_runtime_encoder() {
    app_runtime_comments().run_test(TEST).assert_passes();
}

#[test]
fn nested_records_follow_the_controllers_own_escaping() {
    app_runtime_comments_escaped().run_test(TEST).assert_passes();
}
