//! `tests/emit_and_run/controller_response_forms.rs` in the Spinel binary.

use super::controller_response_forms_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn controllers_answer_as_in_rails() {
    controller_response_forms_app::app().run_spin_test(controller_response_forms_app::TEST).assert_passes();
}
