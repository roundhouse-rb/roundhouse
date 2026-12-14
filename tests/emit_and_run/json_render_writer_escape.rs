use super::json_render_writer_escape_app::{TEST, app, app_escaped};

#[test]
fn a_records_json_is_unescaped_where_the_response_policy_is_off() {
    app().run_test(TEST).assert_passes();
}

#[test]
fn a_records_json_escapes_where_the_controller_turns_it_on() {
    app_escaped().run_test(TEST).assert_passes();
}
