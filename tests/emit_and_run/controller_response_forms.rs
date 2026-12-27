//! The controller forms of `controller_response_forms_app`.

use super::controller_response_forms_app;

#[test]
fn controllers_answer_as_in_rails() {
    controller_response_forms_app::app().run_test(controller_response_forms_app::TEST).assert_passes();
}
