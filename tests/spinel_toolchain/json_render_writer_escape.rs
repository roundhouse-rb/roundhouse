//! The native half of `emit_and_run::json_render_writer_escape`.

use super::json_render_writer_escape_app::{TEST, app, app_escaped};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_records_json_is_unescaped_where_the_response_policy_is_off_natively() {
    app().run_spin_test(TEST).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_records_json_escapes_where_the_controller_turns_it_on_natively() {
    app_escaped().run_spin_test(TEST).assert_passes();
}
