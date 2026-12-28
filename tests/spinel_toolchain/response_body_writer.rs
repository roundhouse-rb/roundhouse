//! `response_body_writer_app` in the Spinel binary.

use super::response_body_writer_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn response_body_writer_replaces_the_rendered_body() {
    response_body_writer_app::app().run_spin_test("test/ledgers_controller_test.rb").assert_passes();
}
